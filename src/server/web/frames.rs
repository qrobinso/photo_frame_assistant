use super::*;
use crate::{
    render::{self, Output, Panel, Profile},
    server::{now_ms, profiles::Recipe},
};
pub fn list(db: &Connection) -> Result<Vec<Value>> {
    let mut frames = rows(
        db,
        "SELECT f.*,f.frame_type type,unixepoch(last_wake_time)*1000 last_ms,unixepoch(next_wake_time)*1000 next_ms, (unixepoch()-unixepoch(last_wake_time))/60 age,(unixepoch(next_wake_time)-unixepoch())/60 due,c.entry_id,s.pending FROM photo_frame f LEFT JOIN pfa_playback c ON c.frame_id=f.id LEFT JOIN pfa_settings s ON s.frame_id=f.id ORDER BY f.\"order\",f.name",
        [],
    )?;
    let hour = now_ms() / 3600000 % 24;
    for f in &mut frames {
        let (a, b) = (
            f["deep_sleep_start"].as_i64().unwrap_or(0),
            f["deep_sleep_end"].as_i64().unwrap_or(0),
        );
        let deep = f["deep_sleep_enabled"] == true
            && if a > b {
                hour >= a || hour < b
            } else {
                hour >= a && hour < b
            };
        let age = f["age"].as_i64();
        let due = f["due"].as_i64();
        f["status"] = match age {
            None => json!([0, "Never Connected", "#dc3545"]),
            _ if deep => json!([3, "In Deep Sleep", "#6f42c1"]),
            Some(0..=5) => json!([2, "Online", "#28a745"]),
            Some(n)
                if due.unwrap_or(f["sleep_interval"].as_f64().unwrap_or(5.) as i64 - n) >= -12 =>
            {
                json!([1, "Sleeping", "#ffc107"])
            }
            _ => json!([0, "Offline", "#dc3545"]),
        };
        f["last_wake_relative"] = json!(age.map(|n| format!("{n}m ago")).unwrap_or("Never".into()));
        f["next_wake_relative"] =
            json!(due.map(|n| format!("in {n}m")).unwrap_or("Unknown".into()));
        f["deep_sleep_status"] = json!(deep);
    }
    Ok(frames)
}
pub fn entries(db: &Connection, p: &Value) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT p.*,e.id entry_id,e.\"order\" FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=? ORDER BY e.\"order\",e.id",
        [p.as_i64()],
    )
}
fn choose<'a>(db: &Connection, f: &Value, items: &'a [Value], action: &str) -> Result<&'a Value> {
    if items.is_empty() {
        return Err(MISSING);
    }
    let by_entry = |v: &Value| items.iter().position(|e| e["entry_id"] == *v);
    let current = by_entry(&f["entry_id"])
        .or_else(|| items.iter().position(|e| e["id"] == f["current_photo_id"]));
    if action == "prev" {
        if f["shuffle_enabled"] == true {
            let history = rows(
                db,
                "SELECT entry_id FROM pfa_history WHERE frame_id=? ORDER BY id DESC LIMIT 32",
                [name(&f["id"])?],
            )?;
            if let Some(i) = history
                .iter()
                .skip(1)
                .find_map(|v| by_entry(&v["entry_id"]))
            {
                return Ok(&items[i]);
            }
        }
        return Ok(&items[(current.unwrap_or(0) + items.len() - 1) % items.len()]);
    }
    if action == "peek"
        && let Some(i) = by_entry(&f["pending"])
    {
        return Ok(&items[i]);
    }
    if f["shuffle_enabled"] == true {
        let cycle = rows(
            db,
            "SELECT entry_id FROM pfa_shuffle WHERE frame_id=? ORDER BY position LIMIT 1",
            [name(&f["id"])?],
        )?;
        if let Some(i) = cycle.first().and_then(|e| by_entry(&e["entry_id"])) {
            return Ok(&items[i]);
        }
    }
    Ok(&items[current.map_or(0, |i| (i + 1) % items.len())])
}
pub fn snapshot(db: &Connection, f: &mut Value, items: &[Value]) -> Result<()> {
    f["current_photo"] = rows(
        db,
        "SELECT * FROM pfa_stills WHERE id=?",
        [f["current_photo_id"].as_i64()],
    )?
    .pop()
    .unwrap_or_default();
    f["next_photo"] = if items.is_empty() {
        Value::Null
    } else {
        choose(db, f, items, "peek")?.clone()
    };
    Ok(())
}
fn filename(f: &Value, key: &str) -> Value {
    let photo = &f[key];
    let field = if f["orientation"] == "landscape" {
        "landscape_version"
    } else {
        "portrait_version"
    };
    if photo[field].as_str().is_some_and(|s| !s.is_empty()) {
        photo[field].clone()
    } else {
        photo["filename"].clone()
    }
}
fn number(d: &Value, key: &str, def: f64) -> Result<f64> {
    if d.get(key).is_none() {
        return Ok(def);
    }
    d[key]
        .as_f64()
        .or_else(|| d[key].as_str()?.parse().ok())
        .filter(|n| n.is_finite())
        .ok_or(INVALID)
}
fn sleep(d: &Value) -> Result<f64> {
    let v = number(d, "sleep_interval", 5.)?;
    if !(0.1..=1440.).contains(&v) {
        return Err(INVALID);
    }
    Ok(v)
}
fn appearance(d: &Value, mut settings: crate::render::Settings) -> Result<crate::render::Settings> {
    settings.contrast_factor =
        number(d, "contrast_factor", settings.contrast_factor.into())? as f32;
    settings.blue_adjustment =
        number(d, "blue_adjustment", settings.blue_adjustment.into())? as f32;
    settings.saturation = number(d, "saturation", settings.saturation.into())? as f32;
    settings.padding = number(d, "padding", settings.padding.into())? as u32;
    settings.validate().map_err(|_| INVALID)?;
    Ok(settings)
}
/// Panel options from the settings page or its preview. The marker field lets
/// any other client save the form without resetting them.
fn panel_options(d: &Value) -> Result<Value> {
    if d.get("render_options").is_none() {
        return Ok(json!({}));
    }
    let on = |key: &str| d[key] == "on" || d[key] == true;
    Ok(json!({
        "palette":d["palette"].as_str().filter(|s| !s.is_empty()),
        "dither":d["dither"].as_str().unwrap_or("floyd_steinberg"),
        "strength":number(d, "strength", 100.)? as i64,
        "exposure":number(d, "exposure", 0.)? as i64,
        "s_curve":number(d, "s_curve", 0.)? as i64,
        "serpentine":on("serpentine"),
        "lab":on("lab"),
        "solid":on("solid"),
        "line_art":on("line_art"),
    }))
}
fn save_options(db: &Connection, key: &str, options: &Value) -> Result<()> {
    let mut recipe = Recipe::load(db, key)?;
    if !recipe.apply(options) {
        return Err(INVALID);
    }
    recipe.save(db, key)?;
    Ok(())
}
fn get(db: &Connection, key: &str) -> Result<Value> {
    list(db)?
        .into_iter()
        .find(|v| v["id"] == key)
        .ok_or(MISSING)
}
fn navigate(db: &Connection, f: &Value, action: &str) -> Result<Response> {
    let key = name(&f["id"])?;
    let items = entries(db, &f["playlist_id"])?;
    let choice =
        if action == "next" && (f["shuffle_enabled"] == true || f["frame_type"] == "virtual") {
            playback::frame(db, key)?
                .select(db, i64::MAX)?
                .and_then(|s| items.iter().find(|v| v["entry_id"] == s.entry))
        } else {
            None
        };
    let next = match choice {
        Some(item) => item,
        None => choose(db, f, &items, action)?,
    };
    let target = id(&next["entry_id"])?;
    db.execute("INSERT INTO pfa_settings(frame_id,pending) VALUES(?,?) ON CONFLICT(frame_id) DO UPDATE SET pending=excluded.pending",params![key,target])?;
    let virtual_frame = f["frame_type"] == "virtual";
    if virtual_frame {
        db.execute("INSERT INTO pfa_playback(frame_id,playlist_id,entry_id,offered_ms) VALUES(?,?,?,?) ON CONFLICT(frame_id) DO UPDATE SET playlist_id=excluded.playlist_id,entry_id=excluded.entry_id,offered_ms=excluded.offered_ms",params![key,id(&f["playlist_id"])?,target,now_ms()])?;
        db.execute("UPDATE photo_frame SET current_photo_id=?,last_wake_time=datetime('now'),next_wake_time=datetime(unixepoch()+sleep_interval*60,'unixepoch') WHERE id=?",params![id(&next["id"])?,key])?;
        db.execute(
            "UPDATE pfa_settings SET pending=NULL WHERE frame_id=?",
            [key],
        )?;
        db.execute(
            "DELETE FROM pfa_shuffle WHERE frame_id=? AND entry_id=?",
            params![key, target],
        )?;
        db.execute(
            "INSERT INTO pfa_history(frame_id,entry_id) VALUES(?,?)",
            params![key, target],
        )?;
        db.execute("DELETE FROM pfa_history WHERE frame_id=?1 AND id <= (SELECT id FROM pfa_history WHERE frame_id=?1 ORDER BY id DESC LIMIT 1 OFFSET 32)",[key])?;
    }
    Ok(ok(
        json!({"success":true,"queued":!virtual_frame,"current_photo":next["filename"],"next_wake_time":get(db,key)?["next_wake_time"]}),
    ))
}
pub fn command(db: &Connection, key: &str, action: &str, d: &Value) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let f = get(db, key)?;
    match action {
        "next" | "prev" => {
            let _ = navigate(db, &f, action)?;
        }
        "queue" => {
            let target = one(
                db,
                "SELECT e.id FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=? AND p.id=? ORDER BY e.\"order\",e.id LIMIT 1",
                params![id(&f["playlist_id"])?, id(&d["photo_id"])?],
            )?;
            db.execute("INSERT INTO pfa_settings(frame_id,pending) VALUES(?,?) ON CONFLICT(frame_id) DO UPDATE SET pending=excluded.pending",params![key,id(&target["id"])?])?;
            if f["frame_type"] == "virtual" {
                let _ = navigate(db, &f, "next")?;
            }
        }
        "sleep" => {
            let n = number(d, "sleep_interval", 5.)?;
            if !(0.1..=3600.).contains(&n) {
                return Err(INVALID);
            }
            db.execute(
                "UPDATE photo_frame SET sleep_interval=? WHERE id=?",
                params![n, key],
            )?;
        }
        "shuffle" => {
            db.execute(
                "UPDATE photo_frame SET shuffle_enabled=? WHERE id=?",
                params![d["enabled"].as_bool().ok_or(INVALID)?, key],
            )?;
            db.execute("DELETE FROM pfa_shuffle WHERE frame_id=?", [key])?;
        }
        "playlist" => {
            let _ = albums::assign(
                db,
                key,
                if d["playlist_id"].is_null() {
                    None
                } else {
                    Some(id(&d["playlist_id"])?)
                },
            )?;
        }
        "deep_sleep" => {
            db.execute(
                "UPDATE photo_frame SET deep_sleep_enabled=? WHERE id=?",
                params![d["enabled"].as_bool().ok_or(INVALID)?, key],
            )?;
        }
        _ => return Err(INVALID),
    }
    tx.commit()?;
    Ok(())
}
pub fn handle(w: &Worker, m: &str, path: &[&str], d: &Value) -> Result<Response> {
    let db = &w.db;
    let tx = db.unchecked_transaction()?;
    match (m, path) {
        ("POST", ["manage_frames"]) => {
            let virtual_frame = d["frame_type"] == "virtual";
            let generated = format!("v{}", uuid::Uuid::new_v4().simple());
            let key = match name(&d["device_id"]) {
                Ok(key) => key,
                Err(_) if virtual_frame => &generated,
                _ => return Err(INVALID),
            };
            if !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
            {
                return Err(INVALID);
            }
            db.execute("INSERT INTO photo_frame(id,name,frame_type,sleep_interval,orientation,shuffle_enabled,snap_to_hour,deep_sleep_enabled,contrast_factor,saturation,blue_adjustment,padding,overshoot_guard_enabled) VALUES(?,?,?,?,'portrait',0,0,0,1,100,0,0,1)",params![key,name(&d["name"]).unwrap_or(key),if virtual_frame{"virtual"}else{"physical"},sleep(d)?])?;
            albums::ensure(db, key)?;
            tx.commit()?;
            return Ok(Redirect::to("/manage_frames").into_response());
        }
        ("GET", ["api", "frames", "list"]) => {
            let mut frames = list(db)?;
            for f in &mut frames {
                *f =
                    json!({"id":f["id"],"name":f["name"],"type":f["type"],"status":f["status"][0]});
            }
            return Ok(ok(json!({"frames":frames})));
        }
        ("POST", ["api", "frames", "reorder"]) => {
            for (i, v) in d["frame_order"]
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .enumerate()
            {
                db.execute(
                    "UPDATE photo_frame SET \"order\"=? WHERE id=?",
                    params![i as i64, name(v)?],
                )?;
            }
            tx.commit()?;
            return Ok(success());
        }
        _ => (),
    }
    let key = match path {
        ["api", _, key, ..] | ["frames", key, ..] => *key,
        _ => return Err(MISSING),
    };
    let mut f = get(db, key)?;
    let response = match (m, path) {
        ("GET", ["api", "frame", _] | ["api", "frame", _, "status"]) => {
            let items = entries(db, &f["playlist_id"])?;
            snapshot(db, &mut f, &items)?;
            f["next_photo"] = filename(&f, "next_photo");
            f["current_photo"] = filename(&f, "current_photo");
            f["needs_transition"] = json!(f["due"].as_i64().is_some_and(|v| v < 0));
            ok(f)
        }
        ("GET", ["api", "frame", _, action @ ("prev" | "next")]) => navigate(db, &f, action)?,
        ("GET", ["frames", _, "preview"]) => {
            let items = entries(db, &f["playlist_id"])?;
            snapshot(db, &mut f, &items)?;
            let source = f["current_photo"]["filename"]
                .as_str()
                .or_else(|| items.first()?["filename"].as_str())
                .ok_or(MISSING)?;
            let bytes = library::read(&w.uploads, source)?;
            let mut recipe = Recipe::load(db, key)?;
            if !recipe.apply(&panel_options(d)?) {
                return Err(INVALID);
            }
            let opts = appearance(d, recipe.settings)?;
            let epaper = db
                .prepare_cached("SELECT 1 FROM pfa_format WHERE frame_id=? AND kind IN('compressed','epaper','epd')")?
                .exists([key])?;
            if epaper {
                // What the panel will show. Uncalibrated output is also drawn
                // in real ink colours, to make the comparison honest.
                let inks: Profile = opts
                    .palette
                    .as_deref()
                    .unwrap_or("spectra6")
                    .parse()
                    .map_err(|_| INVALID)?;
                let output = Output::Packed {
                    panel: Panel::Seeed,
                    landscape: f["orientation"] == "landscape",
                    profile: Profile::default(),
                    dither: true,
                };
                let layout = if opts.fit {
                    render::Layout::Fit
                } else {
                    render::Layout::Fill
                };
                let shown = render::render_with(&bytes, output, layout, &opts)
                    .and_then(|a| a.preview_in(inks))
                    .map_err(|_| INVALID)?;
                let mut png = std::io::Cursor::new(Vec::new());
                shown.write_to(&mut png, image::ImageFormat::Png)?;
                let headers = [("content-type", "image/png"), ("cache-control", "no-store")];
                return Ok((headers, png.into_inner()).into_response());
            }
            let size = if f["orientation"] == "landscape" {
                (640, 480)
            } else {
                (480, 640)
            };
            let img = crate::render::render_with(
                &bytes,
                crate::render::Output::Jpeg(Some(size)),
                crate::render::Layout::Fill,
                &opts,
            )
            .map_err(|_| INVALID)?;
            (
                [
                    ("content-type", "image/jpeg"),
                    ("cache-control", "no-store"),
                ],
                img.into_bytes(),
            )
                .into_response()
        }
        ("POST", ["frames", _, "playlist"]) => {
            let p = albums::ensure(db, key)?;
            let photos = d["photo_ids"]
                .as_str()
                .ok_or(INVALID)?
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().parse().map_err(|_| INVALID))
                .collect::<Result<Vec<i64>>>()?;
            albums::clear(db, p)?;
            albums::add(db, p, &photos, false, true)?
        }
        ("POST", ["frames", _, "settings"]) => {
            let opts = appearance(d, Default::default())?;
            let on = |key: &str| d[key] == "on" || d[key] == true;
            let hour = |key: &str| {
                number(d, key, 0.).and_then(|x| {
                    if (0.0..24.).contains(&x) {
                        Ok((x as i64 - system::offset()).rem_euclid(24))
                    } else {
                        Err(INVALID)
                    }
                })
            };
            let orientation = match d["orientation"].as_str() {
                Some("landscape") => "landscape",
                _ => "portrait",
            };
            db.execute("UPDATE photo_frame SET name=?,sleep_interval=?,orientation=?,shuffle_enabled=?,snap_to_hour=?,deep_sleep_enabled=?,deep_sleep_start=?,deep_sleep_end=?,contrast_factor=?,saturation=?,blue_adjustment=?,padding=?,overshoot_guard_enabled=? WHERE id=?",params![name(&d["name"])?,sleep(d)?,orientation,on("shuffle_enabled"),on("snap_to_hour"),on("deep_sleep_enabled"),hour("deep_sleep_start")?,hour("deep_sleep_end")?,opts.contrast_factor,opts.saturation,opts.blue_adjustment,opts.padding,on("overshoot_guard_enabled"),key])?;
            db.execute("UPDATE pfa_settings SET config=json_remove(config,'$.contrast_factor','$.saturation','$.blue_adjustment','$.padding','$.overshoot_guard_enabled'),revision=revision+1 WHERE frame_id=?",[key])?;
            let options = panel_options(d)?;
            if options != json!({}) {
                save_options(db, key, &options)?;
            }
            db.execute("DELETE FROM pfa_shuffle WHERE frame_id=?", [key])?;
            if d.get("playlist_id").is_some() {
                let _ = albums::assign(db, key, id(&d["playlist_id"]).ok())?;
            }
            Redirect::to("/manage_frames").into_response()
        }
        ("PUT", ["api", "frames", _]) => {
            let label = name(&d["name"])?;
            db.execute(
                "UPDATE photo_frame SET name=? WHERE id=?",
                params![label, key],
            )?;
            ok(json!({"success":true,"frame":{"id":key,"name":label}}))
        }
        ("PUT", ["api", "frames", _, "playlist"]) => albums::assign(
            db,
            key,
            if d["playlist_id"].is_null() {
                None
            } else {
                Some(id(&d["playlist_id"])?)
            },
        )?,
        ("POST", ["api", "frames", _, "apply-playlist", p]) => {
            albums::assign(db, key, Some(p.parse().map_err(|_| INVALID)?))?
        }
        ("DELETE", ["api", "frames", _, "delete"]) => {
            albums::reset(db, key)?;
            db.execute("DELETE FROM event_log WHERE frame_id=?", [key])?;
            db.execute("DELETE FROM photo_frame WHERE id=?", [key])?;
            success()
        }
        ("POST", ["api", "frames", _, "clear_playlist"]) => albums::assign(db, key, None)?,
        ("POST", ["api", "frames", _, "force_update"]) => {
            if f["status"][0] != 2 {
                return Err(INVALID);
            }
            success()
        }
        ("POST", ["api", "frames", _, "toggle_shuffle"]) => {
            db.execute(
                "UPDATE photo_frame SET shuffle_enabled=NOT coalesce(shuffle_enabled,0) WHERE id=?",
                [key],
            )?;
            db.execute("DELETE FROM pfa_shuffle WHERE frame_id=?", [key])?;
            ok(json!({"success":true,"shuffle_enabled":f["shuffle_enabled"]!=true}))
        }
        ("POST", ["api", "frames", _, "import-settings"]) => {
            let other = name(&d["source_frame_id"])?;
            get(db, other)?;
            const FIELDS: &str = "sleep_interval,orientation,shuffle_enabled,snap_to_hour,deep_sleep_enabled,deep_sleep_start,deep_sleep_end,contrast_factor,saturation,blue_adjustment,padding,overshoot_guard_enabled";
            db.execute(&format!("UPDATE photo_frame SET ({FIELDS})=(SELECT {FIELDS} FROM photo_frame WHERE id=?) WHERE id=?"),params![other,key])?;
            let mut options = Recipe::load(db, other)?.config;
            let current = Recipe::load(db, key)?.config;
            // These describe the board itself, not how its pictures look.
            for field in ["type", "tokens"] {
                options.as_object_mut().ok_or(INVALID)?.remove(field);
                if let Some(v) = current.get(field) {
                    options[field] = v.clone();
                }
            }
            db.execute(
                "UPDATE pfa_settings SET config='{}' WHERE frame_id=?",
                [key],
            )?;
            save_options(db, key, &options)?;
            db.execute("DELETE FROM pfa_shuffle WHERE frame_id=?", [key])?;
            success()
        }
        _ => return Err(MISSING),
    };
    tx.commit()?;
    Ok(response)
}
