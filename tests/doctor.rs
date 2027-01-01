use rusqlite::Connection;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn doctor(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pfa"))
        .current_dir(dir)
        .args(["doctor", "--db", "snapshot.db", "--config", "."])
        .output()
        .unwrap()
}

#[test]
fn reports_impact_without_modifying_the_snapshot_or_exposing_credentials() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    let config = dir.path().join("network_locations.json");
    fs::write(&config, b"private-credential").unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "
        CREATE TABLE photo(id INTEGER PRIMARY KEY,filename TEXT,media_type TEXT);
        CREATE TABLE playlist(id INTEGER PRIMARY KEY);
        CREATE TABLE playlist_entry(id INTEGER PRIMARY KEY,playlist_id INTEGER,photo_id INTEGER);
        CREATE TABLE photo_frame(id TEXT PRIMARY KEY,playlist_id INTEGER);
        INSERT INTO photo VALUES(1,'private-image.png','photo'),(2,'renamed.jpg','video'),
            (3,'clip.MOV',NULL),(4,'other.MP4','photo'),(5,'old.jpg',NULL);
        INSERT INTO playlist VALUES(1),(2),(3),(4);
        INSERT INTO playlist_entry VALUES(1,1,1),(2,1,2),(3,2,3),(4,2,3),(5,4,5),(6,4,4);
        INSERT INTO photo_frame VALUES('a',2),('b',2),('c',1),('d',3);
    ",
        )
        .unwrap();
    let before = fs::read(&path).unwrap();
    let result = doctor(dir.path());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report = String::from_utf8(result.stdout).unwrap();
    for expected in [
        "Video records: 3",
        "Video playlist entries: 4",
        "Playlists containing only video: 1",
        "Frames assigned to video-only playlists: 2",
        "Network locations file: present",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert!(!report.contains("private-"));
    assert!(result.stderr.is_empty());
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read(config).unwrap(), b"private-credential");
}

#[test]
fn missing_database_is_never_created_and_unrecognized_schema_fails() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    let result = doctor(dir.path());
    assert!(!result.status.success());
    assert!(!path.exists());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Inventory failed"));
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated(id INTEGER)")
        .unwrap();
    let result = doctor(dir.path());
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}
