use super::*;
const LIST: &str = "SELECT l.*, (SELECT count(*) FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=l.id) photo_count FROM playlist l ORDER BY l.name";
pub fn list(db: &Connection) -> Result<Vec<Value>> {
    let mut all = rows(db, LIST, [])?;
    let frames = rows(
        db,
        "SELECT id,name,playlist_id FROM photo_frame WHERE playlist_id IS NOT NULL",
        [],
    )?;
    for l in &mut all {
        let linked: Vec<_> = frames
            .iter()
            .filter(|f| f["playlist_id"] == l["id"])
            .collect();
        l["frame_count"] = json!(linked.len());
        l["frames"] = json!(linked);
    }
    Ok(all)
}
pub fn reset(db: &Connection, frame: &str) -> Result<()> {
    for sql in [
        "DELETE FROM pfa_playback WHERE frame_id=?",
        "DELETE FROM pfa_shuffle WHERE frame_id=?",
        "DELETE FROM pfa_history WHERE frame_id=?",
        "UPDATE pfa_settings SET pending=NULL WHERE frame_id=?",
        "UPDATE photo_frame SET current_photo_id=NULL WHERE id=?",
    ] {
        db.execute(sql, [frame])?;
    }
    Ok(())
}
pub fn assign(db: &Connection, frame: &str, pid: Option<i64>) -> Result<Response> {
    let private=pid.is_none() && db.query_row("SELECT count(*)>1 FROM photo_frame WHERE playlist_id=(SELECT playlist_id FROM photo_frame WHERE id=?)",[frame],|r|r.get::<_,bool>(0))?;
    let title = match pid {
        Some(p) => one(db, "SELECT name FROM playlist WHERE id=?", [p])?["name"].clone(),
        None => Value::Null,
    };
    if db.execute(
        "UPDATE photo_frame SET playlist_id=? WHERE id=? AND playlist_id IS NOT ?",
        params![pid, frame, pid],
    )? > 0
    {
        reset(db, frame)?;
    }
    if private {
        let new = ensure(db, frame)?;
        return assign(db, frame, Some(new));
    }
    Ok(ok(
        json!({"success":true,"playlist_id":pid,"playlist_name":title}),
    ))
}
pub fn ensure(db: &Connection, frame: &str) -> Result<i64> {
    let current = one(
        db,
        "SELECT playlist_id,name FROM photo_frame WHERE id=?",
        [frame],
    )?;
    if let Some(p) = current["playlist_id"].as_i64() {
        return Ok(p);
    }
    let title = current["name"].as_str().unwrap_or(frame);
    for i in 1..=1000 {
        let label = if i == 1 {
            format!("{title} Playlist")
        } else {
            format!("{title} Playlist ({i})")
        };
        if db.execute("INSERT OR IGNORE INTO playlist(name,created_at,updated_at) VALUES(?,datetime('now'),datetime('now'))",[label])?==1{
 let p=db.last_insert_rowid();let _=assign(db,frame,Some(p))?;return Ok(p);
 }
    }
    Err(CONFLICT)
}
pub fn invalidate(db: &Connection, p: i64) -> Result<()> {
    db.execute(
        "UPDATE playlist SET updated_at=datetime('now') WHERE id=?",
        [p],
    )?;
    db.execute(
        "DELETE FROM pfa_shuffle WHERE frame_id IN(SELECT id FROM photo_frame WHERE playlist_id=?)",
        [p],
    )?;
    db.execute("DELETE FROM pfa_playback WHERE playlist_id=? AND entry_id NOT IN (SELECT id FROM playlist_entry WHERE playlist_id=?1)",[p])?;
    db.execute("UPDATE pfa_settings SET pending=NULL WHERE pending IS NOT NULL AND frame_id IN (SELECT id FROM photo_frame WHERE playlist_id=?1) AND pending NOT IN (SELECT id FROM playlist_entry WHERE playlist_id=?1)",[p])?;
    Ok(())
}
pub fn add(
    db: &Connection,
    p: i64,
    photos: &[i64],
    front: bool,
    duplicates: bool,
) -> Result<Response> {
    let mut order: i64 = db.query_row(
        if front {
            "SELECT coalesce(min(\"order\"),0) FROM playlist_entry WHERE playlist_id=?"
        } else {
            "SELECT coalesce(max(\"order\")+1,0) FROM playlist_entry WHERE playlist_id=?"
        },
        [p],
        |r| r.get(0),
    )?;
    if front {
        order -= photos.len() as i64;
    }
    let mut added = vec![];
    for photo in photos {
        if !duplicates
            && db
                .prepare_cached("SELECT 1 FROM playlist_entry WHERE playlist_id=? AND photo_id=?")?
                .exists(params![p, photo])?
        {
            continue;
        }
        let mut item = one(
            db,
            "SELECT id photo_id,thumbnail,filename FROM pfa_stills WHERE id=?",
            [photo],
        )?;
        db.execute("INSERT INTO playlist_entry(playlist_id,photo_id,\"order\",date_added) VALUES(?,?,?,datetime('now'))",params![p,photo,order])?;
        item["order"] = json!(order);
        item["id"] = json!(db.last_insert_rowid());
        added.push(item);
        order += 1;
    }
    invalidate(db, p)?;
    Ok(ok(
        json!({"success":true,"added_count":added.len(),"skipped_count":photos.len()-added.len(),"entries":added}),
    ))
}
/// Save the whole list. Photos that stay keep their entry IDs, so frames keep
/// their place. The caller's transaction makes it all or nothing.
fn replace(db: &Connection, p: i64, photos: &[i64]) -> Result<()> {
    let mut old = rows(
        db,
        "SELECT e.id,e.photo_id FROM playlist_entry e JOIN pfa_stills s ON s.id=e.photo_id WHERE e.playlist_id=? ORDER BY e.\"order\",e.id",
        [p],
    )?;
    let first = old.first().map(|e| e["id"].clone());
    let mut head = None;
    for (order, photo) in photos.iter().enumerate() {
        let entry = if let Some(i) = old.iter().position(|e| e["photo_id"] == *photo) {
            let entry = id(&old.remove(i)["id"])?;
            db.execute(
                "UPDATE playlist_entry SET \"order\"=? WHERE id=?",
                params![order as i64, entry],
            )?;
            entry
        } else {
            one(db, "SELECT id FROM pfa_stills WHERE id=?", [photo])?;
            db.execute("INSERT INTO playlist_entry(playlist_id,photo_id,\"order\",date_added) VALUES(?,?,?,datetime('now'))",params![p,photo,order as i64])?;
            db.last_insert_rowid()
        };
        head.get_or_insert(entry);
    }
    let removed = old.iter().any(|e| Some(&e["id"]) == first.as_ref());
    for entry in old {
        db.execute("DELETE FROM playlist_entry WHERE id=?", [id(&entry["id"])?])?;
    }
    invalidate(db, p)?;
    // The editor labels the top photo NEXT, so moving one there queues it.
    if let Some(head) = head
        && !removed
        && first != Some(json!(head))
    {
        db.execute("INSERT INTO pfa_settings(frame_id,pending) SELECT id,?2 FROM photo_frame WHERE playlist_id=?1 ON CONFLICT(frame_id) DO UPDATE SET pending=excluded.pending",params![p,head])?;
    }
    Ok(())
}
pub fn queue(db: &Connection, frame: &str, photo: i64) -> Result<()> {
    let p = ensure(db, frame)?;
    let _ = add(db, p, &[photo], true, false)?;
    let entry = id(&one(
        db,
        "SELECT id FROM playlist_entry WHERE playlist_id=? AND photo_id=? ORDER BY \"order\",id LIMIT 1",
        params![p, photo],
    )?["id"])?;
    db.execute("UPDATE playlist_entry SET \"order\"=(SELECT min(\"order\")-1 FROM playlist_entry WHERE playlist_id=?) WHERE id=?",params![p,entry])?;
    db.execute("INSERT INTO pfa_settings(frame_id,pending) VALUES(?,?) ON CONFLICT(frame_id) DO UPDATE SET pending=excluded.pending",params![frame,entry])?;
    Ok(())
}
pub fn clear(db: &Connection, p: i64) -> Result<()> {
    db.execute("DELETE FROM playlist_entry WHERE playlist_id=? AND photo_id IN (SELECT id FROM pfa_stills)",[p])?;
    invalidate(db, p)
}
pub fn handle(db: &Connection, m: &str, path: &[&str], d: &Value) -> Result<Response> {
    if path.is_empty() && m == "GET" {
        return Ok(ok(json!(list(db)?)));
    }
    let tx = db.unchecked_transaction()?;
    if path.is_empty() && m == "POST" {
        db.execute("INSERT INTO playlist(name,created_at,updated_at) VALUES(?,datetime('now'),datetime('now'))",[name(&d["name"])?])?;
        let row = one(
            db,
            "SELECT * FROM playlist WHERE id=last_insert_rowid()",
            [],
        )?;
        tx.commit()?;
        return Ok((StatusCode::CREATED, Json(row)).into_response());
    }
    let p: i64 = path.first().ok_or(MISSING)?.parse().map_err(|_| MISSING)?;
    one(db, "SELECT id FROM playlist WHERE id=?", [p])?;
    let response = match (m, &path[1..]) {
        ("PUT", []) => {
            db.execute(
                "UPDATE playlist SET name=?,updated_at=datetime('now') WHERE id=?",
                params![name(&d["name"])?, p],
            )?;
            ok(one(db, "SELECT * FROM playlist WHERE id=?", [p])?)
        }
        ("DELETE", []) => {
            let linked = rows(
                db,
                "SELECT id,name FROM photo_frame WHERE playlist_id=?",
                [p],
            )?;
            if !linked.is_empty() && d["force"] != "true" {
                return Ok((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"Playlist in use","frames":linked})),
                )
                    .into_response());
            }
            for f in linked {
                let _ = assign(db, name(&f["id"])?, None)?;
            }
            clear(db, p)?;
            db.execute("DELETE FROM playlist WHERE id=?", [p])?;
            success()
        }
        ("POST", ["entries"]) => {
            let photos = d["photo_ids"]
                .as_array()
                .filter(|x| !x.is_empty())
                .ok_or(INVALID)?
                .iter()
                .map(id)
                .collect::<Result<Vec<_>>>()?;
            add(db, p, &photos, d["position"] == "start", false)?
        }
        ("PUT", ["entries"]) => {
            let photos = d["photo_ids"].as_array().ok_or(INVALID)?;
            replace(db, p, &photos.iter().map(id).collect::<Result<Vec<_>>>()?)?;
            success()
        }
        ("DELETE", ["entries"]) => {
            clear(db, p)?;
            success()
        }
        ("DELETE", ["entries", entry]) => {
            if db.execute("DELETE FROM playlist_entry WHERE playlist_id=? AND id=? AND photo_id IN (SELECT id FROM pfa_stills)",params![p,entry])?!=1{return Err(INVALID);}
            invalidate(db, p)?;
            success()
        }
        ("POST", ["entries", "reorder"]) => {
            let data = d["entries"].as_array().ok_or(INVALID)?;
            let existing = rows(
                db,
                "SELECT e.id,e.\"order\" FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=? ORDER BY e.\"order\",e.id",
                [p],
            )?;
            let mut ids = existing
                .iter()
                .map(|v| id(&v["id"]))
                .collect::<Result<std::collections::HashSet<_>>>()?;
            if ids.len() != data.len() {
                return Err(INVALID);
            }
            for (i, e) in data.iter().enumerate() {
                let key = id(&e["id"])?;
                if !ids.remove(&key) {
                    return Err(INVALID);
                }
                db.execute(
                    "UPDATE playlist_entry SET \"order\"=? WHERE id=?",
                    params![i as i64, key],
                )?;
            }
            invalidate(db, p)?;
            success()
        }
        _ => return Err(MISSING),
    };
    tx.commit()?;
    Ok(response)
}
