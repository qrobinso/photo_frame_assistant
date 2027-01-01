use fernet::Fernet;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use tempfile::{TempDir, tempdir};

fn run(dir: &Path, args: &str, success: bool) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_pfa"))
        .current_dir(dir)
        .args(args.split_whitespace())
        .output()
        .unwrap();
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.success(), success, "{args}: {out}");
    assert!(!out.contains("secret-value"));
    out
}
fn library() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("uploads")).unwrap();
    fs::create_dir(root.join("config")).unwrap();
    fs::write(
        root.join("config/server_settings.json"),
        r#"{"timezone":"UTC","extension":42}"#,
    )
    .unwrap();
    fs::write(
        root.join("config/plugin_secrets.key"),
        Fernet::generate_key(),
    )
    .unwrap();
    image::RgbImage::new(1, 1)
        .save(root.join("uploads/one.png"))
        .unwrap();
    let db = Connection::open(root.join("legacy.db")).unwrap();
    db.execute_batch(include_str!("../src/store/schema.sql"))
        .unwrap();
    db.execute_batch("PRAGMA foreign_keys=OFF;
        CREATE TABLE unrelated(id INTEGER);
        INSERT INTO unrelated VALUES(22);
        INSERT INTO photo(id,filename) VALUES(1,'one.png'),(2,'missing.jpg');
        INSERT INTO playlist(id,name) VALUES(7,'test');
        INSERT INTO playlist_entry(id,playlist_id,photo_id,\"order\") VALUES(8,7,1,2),(9,7,2,0),(10,7,1,1);
        INSERT INTO photo_frame(id,playlist_id,current_photo_id) VALUES('001',7,900);
        INSERT INTO plugin_instance(id,plugin_id,name,config,cron,enabled) VALUES(1,'nasa_apod','n','{\"api_key\":\"secret-value\"}','0 8 * * *',1),(2,'retired','r','{}','0 8 * * *',0);").unwrap();
    dir
}
const PREPARE: &str =
    "prepare --snapshot legacy.db --output trial.db --uploads uploads --config config";
const EXPORT: &str =
    "export-recovery --db trial.db --uploads uploads --config config --output bundle";
fn read(root: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap()
}
#[test]
fn preflight_and_copy_preserve_source_repair_frame_encrypt_and_record_checksums_once() {
    let dir = library();
    let root = dir.path();
    let before = fs::read(root.join("legacy.db")).unwrap();
    let report = run(
        root,
        "doctor --db legacy.db --config config --uploads uploads",
        true,
    );
    for expected in [
        "missing.jpg",
        "001",
        "900",
        "Unsupported plugin",
        "0 8 * * *",
        "Next runs",
        "Disk",
        "Codecs",
        "Port",
        "owner",
        "plaintext",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    let output = run(root, PREPARE, true);
    assert!(output.contains("missing.jpg") && output.contains("900"));
    assert_eq!(before, fs::read(root.join("legacy.db")).unwrap());
    let db = Connection::open(root.join("trial.db")).unwrap();
    let count = |sql| db.query_row::<i64, _, _>(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(
        count("SELECT count(*) FROM photo_frame WHERE current_photo_id IS NULL"),
        1
    );
    assert_eq!(
        count("SELECT old_photo_id FROM pfa_repairs WHERE frame_id='001'"),
        900
    );
    assert_eq!(count("SELECT id FROM unrelated"), 22);
    assert_eq!(count("SELECT count(*) FROM playlist_entry"), 3);
    assert_eq!(count("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    let cipher: String = db
        .query_row(
            "SELECT json_extract(config,'$.api_key') FROM plugin_instance WHERE id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let key =
        Fernet::new(&fs::read_to_string(root.join("config/plugin_secrets.key")).unwrap()).unwrap();
    assert_eq!(
        key.decrypt(cipher.strip_prefix("fernet:").unwrap())
            .unwrap(),
        b"secret-value"
    );
    let manifest: String = db
        .query_row("SELECT manifest FROM pfa_migration", [], |r| r.get(0))
        .unwrap();
    let baseline: Value = serde_json::from_str(&manifest).unwrap();
    assert!(baseline["photo"]["1"]["sha256"].is_string());
    assert!(baseline["photo"]["2"]["sha256"].is_null());
    db.execute("UPDATE photo SET heading='revised' WHERE id=1", [])
        .unwrap();
    run(
        root,
        "prepare --snapshot trial.db --output twice.db --uploads uploads --config config",
        true,
    );
    let again = Connection::open(root.join("twice.db")).unwrap();
    assert_eq!(
        again
            .query_row::<String, _, _>("SELECT manifest FROM pfa_migration", [], |r| r.get(0))
            .unwrap(),
        manifest
    );
}

#[test]
fn blockers_are_reported_before_publishing_a_database() {
    for (sql, expected) in [
        ("ALTER TABLE playlist_entry ADD COLUMN frame_id TEXT", "0.5"),
        ("UPDATE playlist_entry SET photo_id=700 WHERE id=8", "8"),
        ("UPDATE photo_frame SET playlist_id=800", "001"),
        (
            "UPDATE plugin_instance SET config='{\"api_key\":\"fernet:secret-value\"}' WHERE id=1",
            "key",
        ),
        (
            "UPDATE photo SET filename='../config/plugin_secrets.key' WHERE id=1",
            "filename",
        ),
        ("UPDATE photo SET filename='one.png' WHERE id=2", "filename"),
        (
            "UPDATE photo SET filename='plugin_secrets.key' WHERE id=1",
            "filename",
        ),
    ] {
        let dir = library();
        let root = dir.path();
        Connection::open(root.join("legacy.db"))
            .unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; {sql}"))
            .unwrap();
        let report = run(root, PREPARE, false);
        assert!(report.contains(expected), "{report}");
        assert!(!root.join("trial.db").exists());
    }
}

#[test]
fn recovery_reports_ordered_memberships_and_deltas_with_verified_media_and_no_key() {
    let dir = library();
    let root = dir.path();
    run(root, PREPARE, true);
    let db = Connection::open(root.join("trial.db")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
    CREATE TABLE pfa_originals(photo_id INTEGER PRIMARY KEY,filename TEXT);
    INSERT INTO pfa_originals VALUES(1,'one.png');
    UPDATE photo SET filename='edited.png' WHERE id=1;
    INSERT INTO photo(id,filename) VALUES(4,'new.png');
    DELETE FROM playlist_entry WHERE photo_id=2; DELETE FROM photo WHERE id=2;
    INSERT INTO playlist_entry(id,playlist_id,photo_id,\"order\") VALUES(25,7,4,0);",
    )
    .unwrap();
    let key =
        Fernet::new(&fs::read_to_string(root.join("config/plugin_secrets.key")).unwrap()).unwrap();
    let cfg = json!({"api_key":format!("fernet:{}",key.encrypt(b"secret-value-new"))});
    db.execute(
        "UPDATE plugin_instance SET config=? WHERE id=1",
        params![cfg.to_string()],
    )
    .unwrap();
    fs::write(root.join("uploads/edited.png"), b"edit").unwrap();
    fs::write(root.join("uploads/cache"), b"outside").unwrap();
    run(root, EXPORT, false);
    assert!(!root.join("bundle").exists());
    fs::write(root.join("uploads/new.png"), b"added").unwrap();
    run(root, EXPORT, true);
    let report = read(root, "bundle/recovery.json");
    assert_eq!(report["added"], json!([4]));
    assert_eq!(report["changed"], json!([1]));
    assert_eq!(report["removed"], json!([2]));
    assert_eq!(report["playlist_entry"][0]["id"], 25);
    assert_eq!(report["plugin_instance"][0]["config"], cfg);
    assert_eq!(report["photo_frame"][0]["id"], "001");
    for file in ["edited.png", "new.png", "one.png"] {
        assert_eq!(
            fs::read(root.join("bundle/uploads").join(file)).unwrap(),
            fs::read(root.join("uploads").join(file)).unwrap()
        );
    }
    assert!(!root.join("bundle/uploads/cache").exists());
    assert!(!root.join("bundle/config/plugin_secrets.key").exists());
    assert_eq!(
        read(root, "bundle/config/server_settings.json")["extension"],
        42
    );
    let backup = Connection::open(root.join("bundle/backup.db")).unwrap();
    assert_eq!(
        backup
            .query_row::<i64, _, _>("SELECT count(*) FROM photo WHERE id=4", [], |r| r.get(0))
            .unwrap(),
        1
    );
    assert!(read(root, "bundle/checksums.json")["backup.db"].is_string());
    run(root, EXPORT, false);
}

#[test]
fn empty_installations_have_no_spurious_repairs_or_invalid_null_links() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    Connection::open(root.join("blank.db")).unwrap();
    run(root, "doctor --db blank.db", true);
    run(root, "prepare --snapshot blank.db --output copy.db", true);
    let db = Connection::open(root.join("copy.db")).unwrap();
    db.execute_batch("INSERT INTO photo_frame(id) VALUES('001');
    INSERT INTO plugin_instance(id,plugin_id,name,config,cron,enabled) VALUES(1,'clock','Clock','{}','0 8 * * *',1)").unwrap();
    run(root, "prepare --snapshot copy.db --output again.db", true);
    let again = Connection::open(root.join("again.db")).unwrap();
    assert_eq!(
        again
            .query_row::<i64, _, _>("SELECT count(*) FROM pfa_repairs", [], |r| r.get(0))
            .unwrap(),
        0
    );
}

#[test]
fn missing_key_is_never_replaced_even_for_rehearsal() {
    let dir = library();
    let root = dir.path();
    run(root, PREPARE, true);
    fs::remove_file(root.join("config/plugin_secrets.key")).unwrap();
    run(
        root,
        "prepare --snapshot trial.db --output copy.db --config config",
        false,
    );
    run(root, "doctor --db trial.db --config config", false);
    assert!(!root.join("copy.db").exists());
    assert!(!root.join("config/plugin_secrets.key").exists());
}
