//! Inventory and manual rollback support. Mutations are confined to private copies.
use rusqlite::{Connection, OpenFlags, backup::Backup, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const SCHEMA: &str = include_str!("schema.sql");
const TABLES: [&str; 7] = [
    "photo",
    "playlist",
    "photo_frame",
    "playlist_entry",
    "plugin_instance",
    "event_log",
    "plugin_run_log",
];

fn exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?")?
        .exists([name])
}

fn messages(db: &Connection, sql: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
}

fn integrity(db: &Connection) -> Result<()> {
    let checks = messages(db, "PRAGMA integrity_check")?;
    if checks != ["ok"] {
        return Err(format!("SQLite integrity check failed: {}", checks.join(", ")).into());
    }
    Ok(())
}

fn columns(
    db: &Connection,
    table: &str,
) -> rusqlite::Result<BTreeMap<String, (String, bool, bool)>> {
    db.prepare("SELECT name,type,\"notnull\",pk FROM pragma_table_info(?)")?
        .query_map([table], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
        })?
        .collect()
}

// Compare against the shipped schema instead of inferring ownership from row order.
// Nullable metadata is the only column type that may be backfilled with NULL.
fn schema(db: &Connection) -> Result<()> {
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA)?;
    let entries = columns(db, "playlist_entry")?;
    if entries.contains_key("frame_id")
        || entries.contains_key("custom_playlist_id")
        || !entries.contains_key("playlist_id")
        || !columns(db, "photo_frame")?.contains_key("playlist_id")
    {
        return Err("Unknown or dual-playlist schema. Convert a separate copy to central playlists (0.5) first.".into());
    }
    for table in TABLES {
        if !exists(db, table)? {
            if matches!(table, "plugin_instance" | "plugin_run_log" | "event_log") {
                continue;
            }
            return Err(format!("Missing 0.5 table: {table}").into());
        }
        let actual = columns(db, table)?;
        for (col, (ty, required, key)) in columns(&reference, table)? {
            let Some((kind, _, pk)) = actual.get(&col) else {
                if required || key || col == "playlist_id" {
                    return Err(format!("Missing 0.5 column: {table}.{col}").into());
                }
                db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN \"{col}\" {ty}"))?;
                continue;
            };
            let kind = kind.to_ascii_uppercase();
            let text = kind.contains("CHAR") || kind == "TEXT";
            if *pk != key
                || ((col == "id" || col.ends_with("_id"))
                    && match ty.as_str() {
                        "INTEGER" => !kind.contains("INT"),
                        _ => !text,
                    })
            {
                return Err(format!("Unrecognized 0.5 key: {table}.{col}").into());
            }
        }
        let fks = |conn: &Connection| {
            messages(
                conn,
                &format!(
                    "SELECT \"from\" || ':' || \"table\" || ':' || coalesce(\"to\",'id') FROM pragma_foreign_key_list('{table}')"
                ),
            )
        };
        let expected = fks(&reference)?;
        if fks(db)?.iter().any(|fk| !expected.contains(fk)) {
            return Err(format!("Unrecognized 0.5 relationship on {table}").into());
        }
    }
    db.execute_batch(&SCHEMA.replace("CREATE TABLE ", "CREATE TABLE IF NOT EXISTS "))?;
    Ok(())
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.eq_ignore_ascii_case("plugin_secrets.key")
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
}

fn references(db: &Connection) -> Result<()> {
    let mut issues = Vec::new();
    for sql in [
        "SELECT printf('playlist_entry %s: missing playlist %s or photo %s',id,playlist_id,photo_id) FROM playlist_entry
         WHERE playlist_id IS NULL OR playlist_id NOT IN (SELECT id FROM playlist) OR photo_id IS NULL OR photo_id NOT IN (SELECT id FROM photo) OR typeof(\"order\") != 'integer'",
        "SELECT printf('photo_frame %s: missing playlist %s',id,playlist_id) FROM photo_frame WHERE playlist_id IS NOT NULL AND playlist_id NOT IN (SELECT id FROM playlist)",
        "SELECT printf('plugin_instance %s: conflicting owner or missing photo %s',id,photo_id) FROM plugin_instance
         WHERE photo_id IS NOT NULL AND (photo_id NOT IN (SELECT id FROM photo) OR photo_id IN (SELECT photo_id FROM plugin_instance GROUP BY photo_id HAVING count(*)>1)
         OR photo_id IN (SELECT id FROM photo WHERE source!='plugin'))",
        "SELECT printf('photo %s: ambiguous filename',id) FROM photo WHERE filename IN (SELECT filename FROM photo GROUP BY filename HAVING count(*)>1)",
        "SELECT printf('photo_frame row %s: missing key',rowid) FROM photo_frame WHERE id IS NULL OR trim(id)=''",
        "SELECT printf('%s row %s: missing %s',\"table\",rowid,parent) FROM pragma_foreign_key_check",
    ] {
        issues.extend(messages(db,sql)?);
    }
    let mut files =
        db.prepare("SELECT id,filename,portrait_version,landscape_version,thumbnail FROM photo")?;
    let mut rows = files.query([])?;
    while let Some(row) = rows.next()? {
        for i in 1..=4 {
            match row.get::<_, Option<String>>(i)? {
                Some(n) if safe_name(&n) => (),
                None if i != 1 => (),
                _ => issues.push(format!(
                    "photo {}: unsafe or missing filename",
                    row.get::<_, i64>(0)?
                )),
            }
        }
    }
    if !issues.is_empty() {
        return Err(issues.join("\n").into());
    }
    Ok(())
}

/// Run only on a private SQLite backup, before publishing or opening for service.
pub fn validate_copy(db: &Connection) -> Result<()> {
    integrity(db)?;
    let tx = db.unchecked_transaction()?;
    if !tx
        .prepare("SELECT 1 FROM sqlite_schema WHERE type='table'")?
        .exists([])?
    {
        tx.execute_batch(SCHEMA)?;
    }
    schema(&tx)?;
    let migrated = exists(&tx, "pfa_migration")?;
    if exists(&tx, "pfa_playback")? {
        tx.execute("DELETE FROM pfa_playback WHERE frame_id IN (SELECT id FROM photo_frame WHERE current_photo_id IS NOT NULL AND current_photo_id NOT IN (SELECT id FROM photo))",[])?;
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS pfa_migration(baseline TEXT,release TEXT,manifest TEXT);
    CREATE TABLE IF NOT EXISTS pfa_repairs(frame_id TEXT,old_photo_id INTEGER);
    INSERT INTO pfa_repairs SELECT id,current_photo_id FROM photo_frame WHERE current_photo_id IS NOT NULL AND current_photo_id NOT IN (SELECT id FROM photo);
    UPDATE photo_frame SET current_photo_id=NULL WHERE current_photo_id IS NOT NULL AND current_photo_id NOT IN (SELECT id FROM photo);")?;
    references(&tx)?;
    if !migrated {
        tx.execute(
            "INSERT INTO pfa_migration VALUES('0.5',?,NULL)",
            [env!("CARGO_PKG_VERSION")],
        )?;
    } else {
        let valid = tx.query_row(
            "SELECT count(*)=1 AND min(baseline)='0.5' FROM pfa_migration",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        if !valid {
            return Err("Invalid migration marker".into());
        }
    }
    tx.commit()?;
    Ok(())
}

fn read_only(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}
fn volume(label: &str, path: &Path) -> Result<()> {
    let stat = path.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        println!(
            "{label} owner uid={} gid={} mode={:o}",
            stat.uid(),
            stat.gid(),
            stat.mode() & 0o777
        );
    }
    #[cfg(not(unix))]
    println!(
        "{label} owner unavailable, read-only={}",
        stat.permissions().readonly()
    );
    println!(
        "Disk space available on {label}: {} bytes",
        fs2::available_space(path)?
    );
    Ok(())
}

const CONFIG_FILES: [&str; 3] = ["server_settings.json", "mqtt_config.json", ".server_id"];
fn configuration(dir: Option<&Path>) -> Result<chrono_tz::Tz> {
    let mut zone = chrono_tz::UTC;
    let Some(dir) = dir else {
        println!("Configuration: unchecked");
        return Ok(zone);
    };
    if !dir.is_dir() {
        return Err("Invalid configuration directory".into());
    }
    for name in CONFIG_FILES {
        let path = dir.join(name);
        if !path.try_exists()? {
            println!("{name}: absent");
            continue;
        }
        if !path.symlink_metadata()?.is_file() {
            return Err(format!("Unsafe configuration file: {name}").into());
        }
        let bytes = fs::read(path)?;
        if name == ".server_id" {
            let id = std::str::from_utf8(&bytes)?.trim();
            if id.is_empty()
                || id.len() > 45
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err("Invalid discovery identity".into());
            }
        } else {
            let data: Value = serde_json::from_slice(&bytes)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| format!("Invalid {name}"))?;
            if name == "server_settings.json"
                && let Some(t) = data.get("timezone")
            {
                zone = t
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or("Invalid timezone")?;
            }
        }
        println!("{name}: readable");
    }
    Ok(zone)
}

fn credentials(
    db: &Connection,
    dir: Option<&Path>,
    zone: chrono_tz::Tz,
    encrypt: bool,
) -> Result<()> {
    let keyfile = dir.map(|d| d.join("plugin_secrets.key"));
    let key = match keyfile {
        Some(path) if path.try_exists()? => {
            if !path.symlink_metadata()?.is_file() {
                return Err("Unsafe plugin key file".into());
            }
            println!("Plugin key: present");
            Some(
                fernet::Fernet::new(fs::read_to_string(path)?.trim())
                    .ok_or("Invalid plugin key")?,
            )
        }
        _ => {
            println!("Plugin key: unavailable");
            None
        }
    };
    if !exists(db, "plugin_instance")? {
        return Ok(());
    }
    let catalog = crate::plugins::catalog();
    let mut stmt = db.prepare("SELECT id,plugin_id,config,cron,enabled FROM plugin_instance")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let plugin: String = row.get(1)?;
        if !catalog
            .as_array()
            .is_some_and(|l| l.iter().any(|p| p["plugin_id"] == plugin))
        {
            println!("Unsupported plugin instance {id}: {plugin:?}");
        }
        if !encrypt {
            let cron: String = row.get(3)?;
            let enabled: bool = row.get(4)?;
            if let Some(runs) = crate::server::next_runs(&cron, zone) {
                println!(
                    "Schedule {id}: {cron} in {zone}, enabled={enabled}. Next runs: {}",
                    if enabled {
                        runs.join(", ")
                    } else {
                        "disabled".into()
                    }
                );
            } else {
                println!("Schedule {id}: invalid cron")
            }
        }
        let mut cfg: Value = serde_json::from_str(&row.get::<_, String>(2)?)
            .map_err(|_| format!("Invalid configuration for plugin {id}"))?;
        let mut changed = false;
        for (field, value) in cfg.as_object_mut().ok_or("Invalid plugin configuration")? {
            let Some(s) = value.as_str() else { continue };
            if let Some(cipher) = s.strip_prefix("fernet:") {
                if key.as_ref().is_none_or(|k| k.decrypt(cipher).is_err()) {
                    return Err(
                        format!("Missing or mismatched plugin key for instance {id}").into(),
                    );
                }
                println!("Plugin {id}: encrypted credential readable");
            } else if matches!(field.as_str(), "api_key" | "access_token")
                && !matches!(s, "" | "__set__")
            {
                println!("Plugin {id}: plaintext credential");
                if encrypt {
                    let k=key.as_ref().ok_or("Supply --config with the matching plugin key to protect plaintext credentials")?;
                    *value = json!(format!("fernet:{}", k.encrypt(s.as_bytes())));
                    changed = true;
                }
            }
        }
        if changed {
            db.execute(
                "UPDATE plugin_instance SET config=? WHERE id=?",
                params![cfg.to_string(), id],
            )?;
        }
    }
    Ok(())
}

pub fn doctor(
    path: &Path,
    config: Option<&Path>,
    uploads: Option<&Path>,
    port: u16,
) -> Result<super::VideoImpact> {
    let source = read_only(path)?;
    let mut db = Connection::open_in_memory()?;
    Backup::new(&source, &mut db)?.run_to_completion(128, Duration::from_millis(1), None)?;
    integrity(&db)?;
    let tables = messages(
        &db,
        "SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name",
    )?;
    if tables.is_empty() {
        println!("Schema: empty installation");
        db.execute_batch(SCHEMA)?;
    } else if !exists(&db, "playlist_entry")? {
        return Err(
            "Unrecognized schema. Convert a separate copy to central playlists (0.5) first.".into(),
        );
    }
    println!("Schema tables: {}", tables.join(", "));
    for table in TABLES {
        if exists(&db, table)? {
            let n: i64 =
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
            println!("{table}: {n} rows");
        }
    }
    // Metadata-only exports from older inventories do not include ordering.
    let entries = columns(&db, "playlist_entry")?;
    if entries.contains_key("order")
        || entries.contains_key("frame_id")
        || entries.contains_key("custom_playlist_id")
    {
        validate_copy(&db)?;
        repairs(&db)?;
    } else {
        println!("Incomplete schema: missing playlist_entry.order, inventory only");
    }
    for repeated in messages(
        &db,
        "SELECT printf('Repeated membership: playlist %d photo %d x%d',playlist_id,photo_id,count(*)) FROM playlist_entry GROUP BY playlist_id,photo_id HAVING count(*)>1",
    )? {
        println!("{repeated}");
    }
    volume("database", path)?;
    println!("Port: {port} (HTTP)");
    println!(
        "Codecs: JPEG, PNG, GIF, HEIF={}",
        cfg!(feature = "libheif-rs")
    );
    if let Some(c) = config {
        volume("config", c)?
    }
    let zone = configuration(config)?;
    credentials(&db, config, zone, false)?;
    if let Some(root) = uploads {
        volume("uploads", root)?;
        if !root.is_dir() {
            return Err("Invalid uploads directory".into());
        }
        for row in records(&db, "photo")? {
            let Some(file) = row["filename"].as_str().filter(|s| safe_name(s)) else {
                return Err("Unsafe filename".into());
            };
            let path = root.join(file);
            let video = row["media_type"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("video"))
                || file.to_ascii_lowercase().ends_with(".mov")
                || file.to_ascii_lowercase().ends_with(".mp4");
            if !path.symlink_metadata().is_ok_and(|m| m.is_file()) || File::open(&path).is_err() {
                println!("Unavailable photo {}: {}", row["id"], path.display());
            } else if !video
                && (path.metadata()?.len() > crate::render::MAX_BYTES as u64
                    || crate::render::decode(&fs::read(&path)?).is_err())
            {
                println!("Unreadable photo {}: {}", row["id"], path.display());
            }
        }
    } else {
        println!("Uploads: unchecked")
    }
    Ok(super::video_counts(&db)?)
}

fn repairs(db: &Connection) -> Result<()> {
    for repair in messages(
        db,
        "SELECT printf('Frame %s: cleared deleted current photo %s, reset to playlist head',frame_id,old_photo_id) FROM pfa_repairs",
    )? {
        println!("{repair}");
    }
    Ok(())
}

// Only fixed table/ordering names from this module are interpolated.
fn records(db: &Connection, table: &str) -> Result<Vec<Value>> {
    if !exists(db, table)? {
        return Ok(vec![]);
    }
    let order = match table {
        "playlist_entry" => "playlist_id,\"order\",id",
        "pfa_settings" | "pfa_profiles" => "frame_id",
        "pfa_snapshot" | "pfa_schedule" => "instance_id",
        "pfa_originals" => "photo_id",
        "pfa_edits" => "photo_id,revision",
        _ => "id",
    };
    let mut stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))?;
    let mut rows = stmt.query([])?;
    let mut result = vec![];
    while let Some(row) = rows.next()? {
        use rusqlite::types::ValueRef;
        let mut obj = json!({});
        for (i, name) in row.as_ref().column_names().enumerate() {
            obj[name] = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(bytes) => json!(std::str::from_utf8(bytes)?),
                ValueRef::Blob(_) => {
                    return Err(format!("Unexpected binary field in {table}").into());
                }
            }
        }
        result.push(obj);
    }
    Ok(result)
}

fn digest(path: &Path) -> Result<String> {
    if !path.symlink_metadata()?.is_file() {
        return Err("Unsafe media file".into());
    }
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

const LOGICAL: [&str; 5] = [
    "photo",
    "playlist",
    "playlist_entry",
    "photo_frame",
    "plugin_instance",
];
fn manifest(db: &Connection, uploads: Option<&Path>) -> Result<Value> {
    let mut out = json!({});
    for table in LOGICAL {
        out[table] = json!({});
        for row in records(db, table)? {
            let id = row["id"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| row["id"].to_string());
            let mut meta = json!({"revision":format!("{:x}",Sha256::digest(row.to_string()))});
            if table == "photo" {
                let name = row["filename"]
                    .as_str()
                    .filter(|s| safe_name(s))
                    .ok_or("Unsafe filename")?;
                meta["filename"] = json!(name);
                if let Some(dir) = uploads {
                    let path = dir.join(name);
                    match digest(&path) {
                        Ok(hash) => meta["sha256"] = json!(hash),
                        Err(_) => {
                            println!("Unavailable photo {id}: {}", path.display());
                            meta["sha256"] = Value::Null;
                        }
                    }
                }
            }
            out[table][id] = meta;
        }
    }
    Ok(out)
}

/// Never expose the destination if either the database or credential checks fail.
pub fn prepare(
    snapshot: Option<&Path>,
    output: &Path,
    uploads: Option<&Path>,
    config: Option<&Path>,
) -> Result<()> {
    if uploads.is_some_and(|p| !p.is_dir()) {
        return Err("Invalid uploads directory".into());
    }
    let stage = tempfile::tempdir_in(output.parent().unwrap_or(Path::new(".")))?;
    let path = stage.path().join("prepared.db");
    if let Some(src) = snapshot {
        super::playback::prepare(src, &path)?;
    } else {
        super::playback::init(&path)?;
    }
    {
        let db = Connection::open(&path)?;
        let tx = db.unchecked_transaction()?;
        repairs(&tx)?;
        let zone = configuration(config)?;
        credentials(&tx, config, zone, true)?;
        let first = tx.query_row("SELECT manifest IS NULL FROM pfa_migration", [], |r| {
            r.get::<_, bool>(0)
        })?;
        if first {
            let baseline = manifest(&tx, uploads)?;
            tx.execute(
                "UPDATE pfa_migration SET manifest=?",
                [baseline.to_string()],
            )?;
        }
        tx.commit()?;
        integrity(&db)?;
    }
    fs::hard_link(path, output)?;
    Ok(())
}

fn write_json(path: &Path, data: &Value) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(&serde_json::to_vec_pretty(data)?)?;
    file.sync_all()?;
    if serde_json::from_reader::<_, Value>(File::open(path)?)? != *data {
        return Err("Recovery JSON failed verification".into());
    }
    Ok(())
}

fn copy_file(
    root: &Path,
    name: &str,
    dest: &Path,
    required: bool,
    hashes: &mut BTreeMap<String, String>,
) -> Result<()> {
    if !safe_name(name) && name != ".server_id" {
        return Err("Unsafe recovery filename".into());
    }
    let src = root.join(name);
    if !required && !src.try_exists()? {
        return Ok(());
    }
    let hash = digest(&src).map_err(|_| format!("Cannot read recovery file {name:?}"))?;
    fs::copy(&src, dest.join(name))?;
    let folder = dest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Invalid backup directory")?;
    let rel = if folder == "thumbnails" {
        format!("uploads/thumbnails/{name}")
    } else {
        format!("{folder}/{name}")
    };
    hashes.insert(rel, hash);
    Ok(())
}

/// Writers should be paused. A single SQLite snapshot and an allowlist of files
/// referenced from it exclude caches, trash, temporary uploads and key material.
pub fn export_recovery(path: &Path, uploads: &Path, config: &Path, output: &Path) -> Result<()> {
    if output.try_exists()? {
        return Err("Recovery destination already exists".into());
    }
    if !uploads.is_dir() {
        return Err("Invalid uploads directory".into());
    }
    let zone = configuration(Some(config))?;
    let temp = tempfile::tempdir_in(output.parent().unwrap_or(Path::new(".")))?;
    let root = temp.path();
    let backup = root.join("backup.db");
    let mut db = Connection::open(&backup)?;
    Backup::new(&read_only(path)?, &mut db)?.run_to_completion(
        128,
        Duration::from_millis(1),
        None,
    )?;
    db.execute_batch("PRAGMA journal_mode=DELETE")?;
    integrity(&db)?;
    references(&db)?;
    let original: String = db.query_row("SELECT manifest FROM pfa_migration", [], |r| r.get(0))?;
    let baseline: Value = serde_json::from_str(&original)?;
    let before = baseline["photo"]
        .as_object()
        .ok_or("Missing migration baseline")?;
    credentials(&db, Some(config), zone, true)?;
    let current = manifest(&db, Some(uploads))?;
    let mut report =
        json!({"release":env!("CARGO_PKG_VERSION"),"baseline":baseline,"current":current});
    for table in LOGICAL.into_iter().chain([
        "pfa_originals",
        "pfa_edits",
        "pfa_settings",
        "pfa_profiles",
        "pfa_snapshot",
        "pfa_schedule",
    ]) {
        let mut rows = records(&db, table)?;
        if table == "plugin_instance" {
            for row in &mut rows {
                row["config"] = serde_json::from_str(
                    row["config"]
                        .as_str()
                        .ok_or("Invalid plugin configuration")?,
                )?;
            }
        }
        report[table] = json!(rows);
    }
    drop(db);
    let dest = root.join("uploads");
    fs::create_dir_all(dest.join("thumbnails"))?;
    fs::create_dir(root.join("config"))?;
    let mut hashes = BTreeMap::new();
    let mut added = vec![];
    let mut changed = vec![];
    for row in report["photo"].as_array().ok_or("Missing photos")? {
        let id = row["id"].as_i64().ok_or("Invalid photo ID")?;
        let key = id.to_string();
        let old = before.get(&key);
        let now = &current["photo"][&key];
        if old.is_none() {
            added.push(id)
        } else if old != Some(now) {
            changed.push(id)
        }
        let name = now["filename"].as_str().ok_or("Invalid filename")?;
        // A file already missing at cutover is recorded as unavailable. Never
        // silently discard a newly missing file during recovery.
        if now["sha256"].is_null() && old == Some(now) {
            println!("Already unavailable at cutover: photo {id}");
        } else {
            copy_file(uploads, name, &dest, true, &mut hashes)?;
            if now["sha256"].as_str() != hashes.get(&format!("uploads/{name}")).map(String::as_str)
            {
                return Err(format!("Photo {id} changed during recovery").into());
            }
        }
        for col in ["portrait_version", "landscape_version"] {
            if let Some(file) = row[col].as_str() {
                copy_file(uploads, file, &dest, false, &mut hashes)?;
                copy_file(
                    uploads,
                    &format!("{file}.mask.png"),
                    &dest,
                    false,
                    &mut hashes,
                )?;
            }
        }
        if let Some(file) = row["thumbnail"].as_str() {
            let thumb = uploads.join("thumbnails");
            if thumb.is_symlink() {
                return Err("Unsafe thumbnail directory".into());
            }
            copy_file(&thumb, file, &dest.join("thumbnails"), false, &mut hashes)?;
        }
    }
    for (table, col) in [("pfa_originals", "filename"), ("pfa_snapshot", "asset")] {
        for row in report[table].as_array().ok_or("Missing media records")? {
            if let Some(file) = row[col].as_str() {
                copy_file(uploads, file, &dest, true, &mut hashes)?;
            }
        }
    }
    for file in CONFIG_FILES {
        copy_file(config, file, &root.join("config"), false, &mut hashes)?
    }
    let mut removed = before
        .keys()
        .filter(|k| current["photo"].get(k).is_none())
        .map(|k| k.parse::<i64>())
        .collect::<std::result::Result<Vec<_>, _>>()?;
    removed.sort_unstable();
    report["added"] = json!(added);
    report["changed"] = json!(changed);
    report["removed"] = json!(removed);
    write_json(&root.join("recovery.json"), &report)?;
    integrity(&read_only(&backup)?)?;
    for file in ["backup.db", "recovery.json"] {
        hashes.insert(file.into(), digest(&root.join(file))?);
    }
    write_json(&root.join("checksums.json"), &json!(hashes))?;
    for (file, hash) in hashes {
        if digest(&root.join(&file))? != hash {
            return Err(format!("Failed verification: {file}").into());
        }
    }
    fs::rename(root, output)?;
    println!(
        "Verified recovery bundle. Protect the matched key separately. Reconcile edits and deletions manually."
    );
    Ok(())
}
