//! Native plugin host. API writes are short transactions. Provider I/O,
//! composition and durable media writes run off both HTTP workers.
use super::schedule::Schedule;
use super::*;
use crate::plugins;
use chrono::Utc;
use fernet::Fernet;
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub struct Host {
    key: Arc<Fernet>,
    online: bool,
}
const LIST: &str =
    "SELECT i.*,p.filename,p.thumbnail FROM plugin_instance i LEFT JOIN photo p ON p.id=i.photo_id";
fn schema(plugin: &str) -> Option<Value> {
    plugins::catalog()
        .as_array()?
        .iter()
        .find(|p| p["plugin_id"] == plugin)
        .cloned()
}
fn secret(field: &str) -> bool {
    matches!(field, "api_key" | "access_token")
}
fn stored(row: &Value) -> Result<Value> {
    serde_json::from_str(row["config"].as_str().ok_or(INVALID)?).map_err(|_| INVALID)
}
fn reveal(key: &Fernet, mut config: Value) -> Result<Value> {
    for (k, v) in config.as_object_mut().ok_or(INVALID)? {
        if secret(k)
            && let Some(cipher) = v.as_str().and_then(|x| x.strip_prefix("fernet:"))
        {
            let raw = key.decrypt(cipher).map_err(|_| CONFLICT)?;
            *v = json!(String::from_utf8(raw).map_err(|_| CONFLICT)?);
        }
    }
    Ok(config)
}
fn protect(key: &Fernet, mut config: Value, existing: &Value, schema: &Value) -> Result<Value> {
    let fields = config.as_object_mut().ok_or(INVALID)?;
    for (k, v) in fields.iter_mut() {
        if schema["config_schema"].get(k).is_none() {
            return Err(INVALID);
        }
        if secret(k) {
            let s = v.as_str().ok_or(INVALID)?;
            if s == "__set__" {
                *v = existing.get(k).cloned().ok_or(INVALID)?;
            } else if !s.is_empty() {
                *v = json!(format!("fernet:{}", key.encrypt(s.as_bytes())));
            }
        }
    }
    for (k, field) in schema["config_schema"].as_object().ok_or(INVALID)? {
        if field["required"] == true
            && fields
                .get(k)
                .unwrap_or(&field["default"])
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            && field["type"] != "integer"
        {
            return Err(INVALID);
        }
        if let Some(v) = fields.get(k)
            && field["type"] == "select"
            && !field["options"].as_array().is_some_and(|l| l.contains(v))
            && !(k == "timezone"
                && v.as_str()
                    .is_some_and(|s| s.parse::<chrono_tz::Tz>().is_ok()))
        {
            return Err(INVALID);
        }
    }
    Ok(config)
}
fn public(mut row: Value) -> Result<Value> {
    let mut cfg = stored(&row)?;
    let meta = schema(name(&row["plugin_id"])?);
    if let Some(fields) = cfg.as_object_mut() {
        for (k, v) in fields {
            if (secret(k) || meta.is_none() || v.as_str().is_some_and(|s| s.starts_with("fernet:")))
                && *v != ""
            {
                *v = json!("__set__");
            }
        }
    }
    row["config"] = cfg;
    row["supported"] = json!(meta.is_some());
    for (field, url, prefix) in [
        ("filename", "photo_url", "/photos/"),
        ("thumbnail", "thumbnail_url", "/photos/thumbnails/"),
    ] {
        row[url] = json!(row[field].as_str().map(|s| format!("{prefix}{s}")));
    }
    Ok(row)
}
fn instance(db: &Connection, i: i64) -> Result<Value> {
    one(db, &format!("{LIST} WHERE i.id=?"), [i])
}
fn enqueue(db: &Connection, i: i64, minute: Option<i64>) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO pfa_runs(instance_id,minute) VALUES(?,?)",
        params![i, minute],
    )?;
    Ok(())
}
impl Host {
    pub fn start(
        path: &Path,
        uploads: &Path,
        config: &Path,
        online: bool,
    ) -> std::result::Result<Self, Box<dyn Error>> {
        let db = playback::open_trial(path)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS pfa_runs(instance_id INTEGER PRIMARY KEY,minute INTEGER,started INTEGER);
 CREATE TABLE IF NOT EXISTS pfa_schedule(instance_id INTEGER PRIMARY KEY,minute INTEGER,retry_at INTEGER,failures INTEGER DEFAULT 0);
 CREATE TABLE IF NOT EXISTS pfa_snapshot(instance_id INTEGER PRIMARY KEY,snapshot TEXT,asset TEXT);
 UPDATE pfa_runs SET started=NULL WHERE started IS NOT NULL;")?;
        let installed = db
            .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='plugin_instance'")?
            .exists([])?;
        let keyfile = config.join("plugin_secrets.key");
        if !keyfile.exists() {
            if installed
                && db
                    .prepare("SELECT 1 FROM plugin_instance WHERE config LIKE '%fernet:%'")?
                    .exists([])?
            {
                return Err("Missing plugin_secrets.key for imported credentials".into());
            }
            library::save(
                config,
                "plugin_secrets.key",
                Fernet::generate_key().as_bytes(),
            )?;
        }
        let key =
            Arc::new(Fernet::new(fs::read_to_string(keyfile)?.trim()).ok_or("Invalid plugin key")?);
        if installed {
            let tx = db.unchecked_transaction()?;
            for row in rows(&db, "SELECT id,config,plugin_id FROM plugin_instance", [])? {
                let mut cfg = stored(&row)?;
                let _ = reveal(&key, cfg.clone())
                    .map_err(|_| "Plugin key does not match imported configuration")?;
                let mut changed = false;
                if let Some(o) = cfg.as_object_mut() {
                    for (k, v) in o {
                        if secret(k)
                            && let Some(raw) = v
                                .as_str()
                                .filter(|s| !s.is_empty() && !s.starts_with("fernet:"))
                        {
                            *v = json!(format!("fernet:{}", key.encrypt(raw.as_bytes())));
                            changed = true;
                        }
                    }
                }
                if changed {
                    db.execute(
                        "UPDATE plugin_instance SET config=? WHERE id=?",
                        params![cfg.to_string(), id(&row["id"])?],
                    )?;
                }
            }
            tx.commit()?;
            let root = uploads.to_owned();
            let copy = key.clone();
            std::thread::Builder::new()
                .name("pfa-scheduler".into())
                .spawn(move || scheduler(db, root, copy, online))?;
        }
        Ok(Self { key, online })
    }
    pub fn api(&self, w: &Worker, m: &str, path: &[&str], d: &Value) -> Result<Response> {
        let db = &w.db;
        match (m, path) {
            ("GET", ["available"]) => return Ok(ok(plugins::catalog())),
            ("POST", ["reload"]) => {
                return Ok(ok(
                    json!({"success":true,"count":plugins::catalog().as_array().unwrap().len()}),
                ));
            }
            ("GET", ["instances"]) => {
                return Ok(ok(json!(
                    rows(db, LIST, [])?
                        .into_iter()
                        .map(public)
                        .collect::<Result<Vec<_>>>()?
                )));
            }
            ("POST", ["instances"]) => {
                let plugin = name(&d["plugin_id"])?;
                let meta = schema(plugin).ok_or(INVALID)?;
                let label = name(&d["name"])?;
                let config = protect(
                    &self.key,
                    d.get("config").cloned().unwrap_or(json!({})),
                    &Value::Null,
                    &meta,
                )?;
                let cron = name(&d["cron"]).unwrap_or(name(&meta["default_cron"])?);
                Schedule::parse(cron).ok_or(INVALID)?;
                let file = library::publish(
                    &w.uploads,
                    include_bytes!("../../../static/images/frame-blank.jpg"),
                    None,
                    None,
                )?;
                let tx = db.unchecked_transaction()?;
                file.record(db, &w.uploads)?;
                db.execute("INSERT INTO photo(filename,thumbnail,heading,source,media_type,uploaded_at) VALUES(?,?,?,'plugin','photo',datetime('now'))",params![file.original,file.thumbnail,label])?;
                let photo = db.last_insert_rowid();
                db.execute("INSERT INTO plugin_instance(plugin_id,name,config,cron,enabled,photo_id,created_at) VALUES(?,?,?,?,1,?,datetime('now'))",params![plugin,label,config.to_string(),cron,photo])?;
                let i = db.last_insert_rowid();
                if self.online || plugin == "clock" {
                    enqueue(db, i, None)?;
                }
                let view = public(instance(db, i)?)?;
                tx.commit()?;
                return Ok((StatusCode::CREATED, Json(view)).into_response());
            }
            _ => (),
        }
        let ["instances", raw, rest @ ..] = path else {
            return Err(MISSING);
        };
        let i = raw.parse().map_err(|_| MISSING)?;
        let tx = db.unchecked_transaction()?;
        let row = instance(db, i)?;
        let plugin = name(&row["plugin_id"])?;
        if matches!((m, rest), ("POST", ["run" | "enable"])) && schema(plugin).is_none() {
            return Err(Failure::Input(410, "Removed in PFA 2.0"));
        }
        match (m, rest) {
            ("GET", []) => return Ok(ok(public(row)?)),
            ("GET", ["history"]) => {
                return Ok(ok(json!(rows(
                    db,
                    "SELECT id,ran_at,success,error,duration_ms FROM plugin_run_log WHERE instance_id=? ORDER BY id DESC LIMIT 50",
                    [i]
                )?)));
            }
            ("DELETE", []) => {
                for sql in [
                    "DELETE FROM pfa_runs WHERE instance_id=?",
                    "DELETE FROM pfa_schedule WHERE instance_id=?",
                    "DELETE FROM pfa_snapshot WHERE instance_id=?",
                    "DELETE FROM plugin_run_log WHERE instance_id=?",
                    "DELETE FROM plugin_instance WHERE id=?",
                ] {
                    db.execute(sql, [i])?;
                }
                if let Ok(photo) = id(&row["photo_id"]) {
                    library::delete(db, photo)?;
                }
                tx.commit()?;
                return Ok(success());
            }
            ("PUT", []) => {
                let label = name(d.get("name").unwrap_or(&row["name"]))?;
                let old = stored(&row)?;
                let config = if let Some(v) = d.get("config") {
                    protect(&self.key, v.clone(), &old, &schema(plugin).ok_or(INVALID)?)?
                } else {
                    old
                };
                let cron = name(d.get("cron").unwrap_or(&row["cron"]))?;
                Schedule::parse(cron).ok_or(INVALID)?;
                db.execute(
                    "UPDATE plugin_instance SET name=?,config=?,cron=? WHERE id=?",
                    params![label, config.to_string(), cron, i],
                )?;
            }
            ("POST", [action @ ("enable" | "disable")]) => {
                db.execute(
                    "UPDATE plugin_instance SET enabled=? WHERE id=?",
                    params![*action == "enable", i],
                )?;
                if *action == "disable" {
                    db.execute("DELETE FROM pfa_runs WHERE instance_id=?", [i])?;
                }
            }
            ("POST", ["run"]) => {
                if !self.online && plugin != "clock" {
                    return Err(Failure::Input(409, "Network providers disabled"));
                }
                enqueue(db, i, None)?;
                tx.commit()?;
                return Ok(success());
            }
            _ => return Err(MISSING),
        }
        let result = public(instance(db, i)?)?;
        tx.commit()?;
        Ok(ok(result))
    }
}
struct Generation {
    files: library::Files,
    snapshot: String,
    asset: Option<String>,
}
fn generate(key: &Fernet, root: &Path, row: &Value) -> Result<Generation> {
    let cfg = reveal(key, stored(row)?)?;
    let snap = plugins::snapshot(name(&row["plugin_id"])?, &cfg).map_err(|s| {
        let delay = s
            .split_once("Retry after ")
            .and_then(|(_, n)| n.split_whitespace().next()?.parse::<u64>().ok());
        if let Some(delay) = delay {
            Failure::Limited(delay)
        } else {
            Failure::Input(502, "Provider returned no usable image")
        }
    })?;
    let render = |wide| snap.render_with_mask(wide).map_err(|_| INVALID);
    let (portrait, a) = render(false)?;
    let (wide, b) = render(true)?;
    let files = library::publish(root, &portrait, None, Some(&wide))?;
    for (source, mask) in [(files.portrait.as_ref(), a), (files.landscape.as_ref(), b)] {
        if mask.iter().any(|&p| p > 0) {
            let mut png = std::io::Cursor::new(Vec::new());
            mask.write_to(&mut png, image::ImageFormat::Png)?;
            library::save(
                root,
                &format!("{}.mask.png", source.ok_or(INVALID)?),
                png.get_ref(),
            )?;
        }
    }
    let asset = if !snap.asset.is_empty() {
        let alias = format!("{}.asset", files.original);
        library::save(root, &alias, &snap.asset)?;
        Some(alias)
    } else {
        None
    };
    Ok(Generation {
        files,
        snapshot: serde_json::to_string(&snap).map_err(|_| INVALID)?,
        asset,
    })
}
fn finish(
    db: &Connection,
    root: &Path,
    row: &Value,
    result: Result<Generation>,
    elapsed: i64,
) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let i = id(&row["id"])?;
    let active = db.execute(
        "DELETE FROM pfa_runs WHERE instance_id=? AND started=?",
        params![i, row["started"].as_i64()],
    )?;
    if active == 0 {
        return Ok(());
    }
    let current = instance(db, i)?;
    if current["config"] != row["config"] || current["photo_id"] != row["photo_id"] {
        tx.commit()?;
        return Ok(());
    }
    let mut error = None;
    let mut wait = 0;
    match result {
        Ok(g) => {
            let f = g.files;
            f.record(db, root)?;
            if let Some(ref asset) = g.asset {
                library::track(db, root, asset)?;
            }
            db.execute("UPDATE photo SET filename=?,thumbnail=?,portrait_version=?,landscape_version=?,uploaded_at=datetime('now') WHERE id=?",params![f.original,f.thumbnail,f.portrait,f.landscape,id(&row["photo_id"])?])?;
            db.execute(
                "INSERT OR REPLACE INTO pfa_snapshot VALUES(?,?,?)",
                params![i, g.snapshot, g.asset],
            )?;
        }
        Err(e) => {
            wait = match e {
                Failure::Limited(n) => n.clamp(1, 86400) as i64,
                _ => 60,
            };
            error = Some("Generation failed. Previous image retained.");
        }
    }
    db.execute("UPDATE plugin_instance SET last_run_at=datetime('now'),last_run_ok=?,last_error=? WHERE id=?",params![error.is_none(),error,i])?;
    db.execute("INSERT INTO plugin_run_log(instance_id,ran_at,success,error,duration_ms) VALUES(?,datetime('now'),?,?,?)",params![i,error.is_none(),error,elapsed])?;
    db.execute("DELETE FROM plugin_run_log WHERE instance_id=?1 AND id NOT IN (SELECT id FROM plugin_run_log WHERE instance_id=?1 ORDER BY id DESC LIMIT 100)",[i])?;
    db.execute("INSERT INTO pfa_schedule(instance_id,retry_at,failures) VALUES(?,unixepoch()+?,?) ON CONFLICT(instance_id) DO UPDATE SET retry_at=unixepoch()+max(?2,min(3600,?2*(1<<min(6,failures)))),failures=CASE WHEN ?3 THEN failures+1 ELSE 0 END",params![i,wait,error.is_some()])?;
    tx.commit()?;
    Ok(())
}
/// Whether every frame showing this photo is asleep for a while yet. Running
/// just before the first one wakes gives it fresh content and skips the runs
/// nobody would see. Keep the plain schedule whenever the wake is uncertain.
fn asleep(db: &Connection, photo: &Value, minute: i64) -> Result<bool> {
    const LEAD: f64 = 90.; // Fetch, render and pre-render.
    let now = minute * 60;
    let mut found = false;
    for f in rows(
        db,
        "SELECT f.frame_type,unixepoch(f.last_wake_time) last,unixepoch(f.next_wake_time) next,w.drift
         FROM photo_frame f LEFT JOIN pfa_wake w ON w.frame_id=f.id
         WHERE f.playlist_id IN (SELECT playlist_id FROM playlist_entry WHERE photo_id=?)",
        [photo.as_i64()],
    )? {
        if f["frame_type"] == "virtual" {
            return Ok(false);
        }
        let Some(next) = f["next"].as_i64() else {
            continue; // Never connected.
        };
        if now - next > 86_400 {
            continue; // Gone.
        }
        let (Some(last), Some(drift)) = (f["last"].as_i64(), f["drift"].as_f64()) else {
            return Ok(false);
        };
        // This check runs once a minute, so open on the last one before.
        let opens = next as f64 - drift * (next - last) as f64 - LEAD;
        if (now + 60) as f64 >= opens {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}
fn schedule(db: &Connection, minute: i64, zone: chrono_tz::Tz) -> Result<()> {
    for row in rows(
        db,
        "SELECT i.id,i.cron,i.plugin_id,i.photo_id,s.minute FROM plugin_instance i LEFT JOIN pfa_schedule s ON s.instance_id=i.id WHERE i.enabled=1 AND coalesce(s.retry_at,0)<=unixepoch()",
        [],
    )? {
        if schema(name(&row["plugin_id"])?).is_none() {
            continue;
        }
        let Some(cron) = row["cron"].as_str().and_then(Schedule::parse) else {
            continue;
        };
        let since = row["minute"]
            .as_i64()
            .unwrap_or(minute - 1)
            .max(minute - 1440);
        let due = (since + 1..=minute).rev().find(|t| {
            chrono::DateTime::from_timestamp(*t * 60, 0).is_some_and(|n| cron.matches(n, zone))
        });
        let i = id(&row["id"])?;
        if let Some(t) = due
            && t > minute - 720
            && asleep(db, &row["photo_id"], minute)?
        {
            // Leave it due. A new instance has no starting point to keep.
            if row["minute"].is_null() {
                db.execute("INSERT INTO pfa_schedule(instance_id,minute) VALUES(?,?) ON CONFLICT(instance_id) DO UPDATE SET minute=excluded.minute",params![i,t-1])?;
            }
            continue;
        }
        let tx = db.unchecked_transaction()?;
        if let Some(t) = due {
            enqueue(db, i, Some(t))?;
        }
        db.execute("INSERT INTO pfa_schedule(instance_id,minute) VALUES(?,?) ON CONFLICT(instance_id) DO UPDATE SET minute=excluded.minute",params![i,minute])?;
        tx.commit()?;
    }
    Ok(())
}
fn scheduler(db: Connection, root: PathBuf, key: Arc<Fernet>, online: bool) {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut running = 0;
    let mut last = -1;
    let mut maintenance = 0;
    let zone = std::env::var("TZ")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(chrono_tz::UTC);
    loop {
        while let Ok((row, result, elapsed)) = rx.try_recv() {
            running -= 1;
            if let Err(e) = finish(&db, &root, &row, result, elapsed) {
                eprintln!("Plugin publication failed: {e}");
            }
        }
        let minute = Utc::now().timestamp() / 60;
        if online && minute >= maintenance {
            if let Err(err) = library::collect(&db, &root) {
                eprintln!("Media collection failed: {err}");
            }
            maintenance = minute
                + 60 * system::settings()["cleanup_interval"]
                    .as_i64()
                    .unwrap_or(24);
        }
        if online && minute != last && schedule(&db, minute, zone).is_ok() {
            last = minute;
        }
        if running < 4
            && let Ok(queued) = rows(
                &db,
                "SELECT i.* FROM pfa_runs r JOIN plugin_instance i ON i.id=r.instance_id WHERE r.started IS NULL AND (?1 OR i.plugin_id='clock') LIMIT 4",
                [online],
            )
        {
            for mut row in queued {
                if running == 4 {
                    break;
                }
                let stamp = super::super::now_ms();
                if !matches!(
                    db.execute(
                        "UPDATE pfa_runs SET started=? WHERE instance_id=? AND started IS NULL",
                        params![stamp, row["id"].as_i64()]
                    ),
                    Ok(1)
                ) {
                    continue;
                }
                row["started"] = json!(stamp);
                running += 1;
                let (key, root, tx) = (key.clone(), root.clone(), tx.clone());
                std::thread::spawn(move || {
                    let now = Instant::now();
                    let result = std::panic::catch_unwind(|| generate(&key, &root, &row))
                        .unwrap_or(Err(INVALID));
                    let _ = tx.send((row, result, now.elapsed().as_millis() as i64));
                });
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugins_removed_since_0_5_are_never_scheduled() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE plugin_instance(id INTEGER PRIMARY KEY,plugin_id TEXT,cron TEXT,enabled INTEGER,photo_id INTEGER);
            CREATE TABLE pfa_runs(instance_id INTEGER PRIMARY KEY,minute INTEGER,started INTEGER);
            CREATE TABLE pfa_schedule(instance_id INTEGER PRIMARY KEY,minute INTEGER,retry_at INTEGER,failures INTEGER DEFAULT 0);
            INSERT INTO plugin_instance VALUES(1,'immich','* * * * *',1,1),(2,'clock','* * * * *',1,2);")
        .unwrap();
        db.execute_batch(FRAMES).unwrap();
        schedule(&db, Utc::now().timestamp() / 60, chrono_tz::UTC).unwrap();
        let queued = rows(&db, "SELECT instance_id FROM pfa_runs", []).unwrap();
        assert_eq!(queued, [json!({"instance_id":2})]);
    }

    const FRAMES: &str = "CREATE TABLE photo_frame(id TEXT,playlist_id INTEGER,frame_type TEXT,last_wake_time TEXT,next_wake_time TEXT);
        CREATE TABLE playlist_entry(playlist_id INTEGER,photo_id INTEGER);
        CREATE TABLE pfa_wake(frame_id TEXT PRIMARY KEY,drift REAL);";

    /// Minutes at which an every-`cron` clock runs during `span`, with a frame
    /// that slept at minute 0 and is due at minute `wake`.
    fn runs(cron: &str, wake: i64, span: i64, extra: &str) -> Vec<i64> {
        const START: i64 = 28_000_040; // 20 minutes past an hour
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(FRAMES).unwrap();
        db.execute_batch("CREATE TABLE plugin_instance(id INTEGER PRIMARY KEY,plugin_id TEXT,cron TEXT,enabled INTEGER,photo_id INTEGER);
            CREATE TABLE pfa_runs(instance_id INTEGER PRIMARY KEY,minute INTEGER,started INTEGER);
            CREATE TABLE pfa_schedule(instance_id INTEGER PRIMARY KEY,minute INTEGER,retry_at INTEGER,failures INTEGER DEFAULT 0);
            INSERT INTO playlist_entry VALUES(1,7);
            INSERT INTO pfa_wake VALUES('a',0);")
        .unwrap();
        db.execute(
            "INSERT INTO plugin_instance VALUES(1,'clock',?,1,7)",
            [cron],
        )
        .unwrap();
        db.execute("INSERT INTO photo_frame VALUES('a',1,'physical',datetime(?1*60,'unixepoch'),datetime((?1+?2)*60,'unixepoch'))", [START, wake]).unwrap();
        db.execute_batch(extra).unwrap();
        (1..=span)
            .filter(|m| {
                schedule(&db, START + m, chrono_tz::UTC).unwrap();
                db.execute("DELETE FROM pfa_runs", []).unwrap() > 0
            })
            .collect()
    }
    #[test]
    fn due_plugins_wait_until_just_before_a_sleeping_frame_wakes() {
        assert_eq!(runs("* * * * *", 30, 30, ""), [28, 29, 30]);
        // Due at minute 40, kept until the wake at minute 60.
        assert_eq!(runs("0 * * * *", 60, 60, ""), [58]);
        // Nothing new is due before this wake.
        assert!(runs("0 * * * *", 30, 30, "").is_empty());
        // This board's clock gains 5%, so it arrives 6 minutes early.
        assert_eq!(
            runs("0 * * * *", 120, 120, "UPDATE pfa_wake SET drift=.05"),
            [112]
        );
        // The earliest of several frames decides.
        let two = "INSERT INTO photo_frame SELECT 'b',1,'physical',last_wake_time,datetime(next_wake_time,'-10 minutes') FROM photo_frame; INSERT INTO pfa_wake VALUES('b',0);";
        assert_eq!(runs("0 * * * *", 60, 49, two), [48]);
        // Due at minute 40. No sleep holds a run for more than 12 hours.
        assert_eq!(runs("0 12 * * *", 5000, 1440, ""), [760]);
    }
    #[test]
    fn plugins_keep_their_schedule_without_a_wake_to_aim_for() {
        let all = |extra| assert_eq!(runs("* * * * *", 30, 5, extra), [1, 2, 3, 4, 5], "{extra}");
        all("DELETE FROM playlist_entry"); // Gallery only.
        all("UPDATE photo_frame SET frame_type='virtual'");
        all("DELETE FROM pfa_wake"); // No timed wake measured yet.
        all("UPDATE photo_frame SET next_wake_time=last_wake_time"); // Overdue.
        all("UPDATE photo_frame SET next_wake_time=NULL");
        // A frame that left days ago does not stop the saving for another.
        let gone = "INSERT INTO photo_frame VALUES('old',1,'physical','2020-01-01','2020-01-02')";
        assert!(runs("* * * * *", 30, 5, gone).is_empty());
    }
}
