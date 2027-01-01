use image::{Rgb, RgbImage};
use rusqlite::Connection;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::tempdir;

fn cli(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pfa"));
    c.current_dir(dir);
    c
}
struct Server(Child, String);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Server {
    fn start(dir: &Path) -> Self {
        let mut child = cli(dir)
            .args([
                "serve",
                "--db",
                "trial.db",
                "--uploads",
                "uploads",
                "--port",
                "0",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.starts_with("http://127.0.0.1:"), "{line:?}");
        Self(child, line.trim().trim_start_matches("http://").to_owned())
    }
    fn request(&self, method: &str, url: &str) -> (String, Vec<u8>) {
        self.send(method, url, "")
    }
    fn send(&self, method: &str, url: &str, payload: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(&self.1).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(12))).unwrap();
        write!(
            s,
            "{method} {url} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",payload.len()
        )
        .unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        let end = bytes.windows(4).position(|b| b == b"\r\n\r\n").unwrap();
        let headers = String::from_utf8(bytes[..end].to_vec())
            .unwrap()
            .to_lowercase();
        (headers, bytes.split_off(end + 4))
    }
    fn image(&self, id: &str, kind: &str, photo: i64) -> (String, Vec<u8>) {
        let (headers, body) = self.request(
            "GET",
            &format!("/api/next_photo?device_id={id}&type={kind}"),
        );
        assert!(headers.starts_with("http/1.1 200"), "{headers}");
        // The e-paper boards get a content token. Everything else keeps numeric IDs.
        if photo != 0 && matches!(kind, "compressed" | "epaper" | "epd") {
            assert!(headers.contains("x-photo-id: r2-"), "{headers}");
            let file = if photo == 7 { "red" } else { "broken" };
            assert!(headers.contains(&format!("x-photo-filename: {file}.png")));
        } else {
            assert!(headers.contains(&format!("x-photo-id: {photo}")));
        }
        assert!(headers.contains(&format!("content-length: {}", body.len())));
        assert!(!headers.contains("transfer-encoding") && !headers.contains("content-encoding"));
        (headers, body)
    }
}

fn fixture(dir: &Path) {
    fs::create_dir(dir.join("uploads")).unwrap();
    RgbImage::from_pixel(3, 4, Rgb([255, 0, 0]))
        .save(dir.join("uploads/red.png"))
        .unwrap();
    fs::write(dir.join("uploads/broken.png"), b"corrupt").unwrap();
    Connection::open(dir.join("legacy.db")).unwrap().execute_batch("
      CREATE TABLE photo_frame(id TEXT PRIMARY KEY, playlist_id INTEGER, orientation TEXT DEFAULT 'portrait', shuffle_enabled INTEGER DEFAULT 0, screen_resolution TEXT, capabilities TEXT, current_photo_id INTEGER, sleep_interval REAL DEFAULT 5, last_wake_time DATETIME, next_wake_time DATETIME,
         name TEXT,manufacturer TEXT,model TEXT,hardware_rev TEXT,firmware_rev TEXT,aspect_ratio TEXT,os TEXT,
         diagnostics TEXT,last_diagnostic DATETIME,battery_level REAL,frame_type TEXT,
         deep_sleep_enabled INTEGER,deep_sleep_start INTEGER,deep_sleep_end INTEGER,snap_to_hour INTEGER,
         contrast_factor REAL,saturation INTEGER,blue_adjustment INTEGER,padding INTEGER,overshoot_guard_enabled INTEGER);
      CREATE TABLE playlist(id INTEGER PRIMARY KEY,name TEXT UNIQUE, created_at DATETIME,updated_at DATETIME);
      CREATE TABLE photo(id INTEGER PRIMARY KEY,filename TEXT,media_type TEXT,portrait_version TEXT,landscape_version TEXT);
      CREATE TABLE playlist_entry(id INTEGER PRIMARY KEY,playlist_id INTEGER,photo_id INTEGER,\"order\" INTEGER);
      CREATE TABLE event_log(id INTEGER PRIMARY KEY, frame_id TEXT,event_type TEXT,source TEXT,timestamp DATETIME,details TEXT);
      INSERT INTO playlist(id) VALUES (1),(2);
      INSERT INTO photo_frame(id,playlist_id) VALUES ('001',1),('1',1),('empty',2);
      UPDATE photo_frame SET capabilities='{\"screen_type\":\"E-Paper\"}' WHERE id='001';
      INSERT INTO photo(id,filename,media_type) VALUES (7,'red.png','photo'),(8,'broken.png','photo'),(9,'clip.MOV','video');
      INSERT INTO playlist_entry VALUES(11,1,7,0),(12,1,9,1),(13,1,8,2),(14,1,7,3),(15,2,9,0);
    ").unwrap();
    let result = cli(dir)
        .args(["prepare", "--snapshot", "legacy.db", "--output", "trial.db"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn real_http_replays_without_skips_and_keeps_two_cursors_independent() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let db = Connection::open(dir.join("trial.db")).unwrap();
    let server = Server::start(dir);
    let (headers, red) = server.image("001", "compressed", 7);
    assert!(
        headers.contains("content-type: application/octet-stream")
            && headers.contains("x-photo-filename: red.png")
    );
    assert_eq!(red.len(), 960000);
    assert!(red.iter().all(|v| *v == 0x33));
    let (headers, packed) = server.image("001", "epd", 7);
    assert!(headers.contains("x-pfa-cache: miss"));
    assert!(packed.iter().all(|v| *v == 0x66));
    assert_eq!(server.image("001", "rgb565", 7).1, packed);
    let (headers, other) = server.image("1", "epaper", 7);
    assert!(headers.contains("x-pfa-cache: hit"));
    assert_eq!(other, packed);
    assert_eq!(server.image("1", "rgb565", 7).1.len(), 153600);
    assert!(server.image("1", "jpeg", 7).1.starts_with(&[255, 216]));
    let events = || {
        db.query_row("SELECT count(*) FROM event_log", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(events(), 2);
    drop(server);
    let server = Server::start(dir);
    assert!(
        server
            .image("001", "epaper", 7)
            .0
            .contains("x-pfa-cache: hit")
    );
    assert_eq!(events(), 2);
    db.execute(
        "UPDATE pfa_playback SET offered_ms=0 WHERE frame_id='001'",
        [],
    )
    .unwrap();
    let (failed, _) = server.request("GET", "/api/next_photo?device_id=001&type=epaper");
    assert!(failed.contains("503"), "{failed}");
    assert_eq!(events(), 2);
    let cursor = |id: &str| {
        db.query_row(
            "SELECT entry_id FROM pfa_playback WHERE frame_id=?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(cursor("001"), 11);
    RgbImage::from_pixel(3, 4, Rgb([0, 0, 255]))
        .save(dir.join("uploads/broken.png"))
        .unwrap();
    assert!(
        server
            .image("001", "epaper", 8)
            .1
            .iter()
            .all(|b| *b == 0xdd)
    );
    assert_eq!((cursor("001"), cursor("1")), (13, 11));
    assert_eq!(events(), 3);
    assert_eq!(
        db.query_row("SELECT sum(id * \"order\") FROM playlist_entry", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        80
    );
    assert_eq!(fs::read_dir(dir.join("uploads")).unwrap().count(), 2);
}

#[test]
fn isolated_trial_never_writes_source_or_serves_outside_uploads() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let prior = fs::read(dir.join("legacy.db")).unwrap();
    assert!(
        !cli(dir)
            .args(["prepare", "--snapshot", "legacy.db", "--output", "trial.db"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let server = Server::start(dir);
    assert_eq!(server.image("empty", "epaper", 0).1.len(), 960000);
    assert_eq!(server.image("unknown", "compressed", 0).1.len(), 960000);
    assert!(
        server
            .request("HEAD", "/api/next_photo?device_id=1")
            .0
            .contains("405")
    );
    let db = Connection::open(dir.join("trial.db")).unwrap();
    db.execute("UPDATE photo SET filename='../legacy.db' WHERE id=7", [])
        .unwrap();
    assert!(
        server
            .request("GET", "/api/next_photo?device_id=1")
            .0
            .contains("503")
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM pfa_playback", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(fs::read(dir.join("legacy.db")).unwrap(), prior);
}

#[test]
fn concurrent_retries_share_one_render_and_replacements_invalidate_cache() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let server = Server::start(dir);
    let misses = std::thread::scope(|scope| {
        let requests: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| server.image("001", "epaper", 7)))
            .collect();
        requests
            .into_iter()
            .map(|job| job.join().unwrap())
            .filter(|(headers, _)| headers.contains("x-pfa-cache: miss"))
            .count()
    });
    assert_eq!(misses, 1);
    let changed = dir.join("replacement.png");
    RgbImage::from_pixel(3, 4, Rgb([0, 255, 0]))
        .save(&changed)
        .unwrap();
    fs::rename(changed, dir.join("uploads/red.png")).unwrap();
    let (headers, body) = server.image("001", "epaper", 7);
    assert!(headers.contains("x-pfa-cache: miss"));
    assert!(body.iter().all(|v| *v == 0x22));
    let db = Connection::open(dir.join("trial.db")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM event_log", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn membership_cursor_wraps_and_failed_event_rolls_back_the_offer() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let db = Connection::open(dir.join("trial.db")).unwrap();
    db.execute_batch("DELETE FROM playlist_entry WHERE id=13;
        CREATE TRIGGER fail_event BEFORE INSERT ON event_log BEGIN SELECT RAISE(ABORT,'event failed'); END;").unwrap();
    let server = Server::start(dir);
    let (status, _) = server.request("GET", "/api/next_photo?device_id=001&type=compressed");
    assert!(status.starts_with("http/1.1 503"));
    assert_eq!(
        db.query_row("SELECT count(*) FROM pfa_playback", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(current_photo_id) FROM photo_frame", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER fail_event").unwrap();
    for expected in [11, 14, 11] {
        db.execute("UPDATE pfa_playback SET offered_ms=0", [])
            .unwrap();
        server.image("001", "compressed", 7);
        let entry: i64 = db
            .query_row("SELECT entry_id FROM pfa_playback", [], |r| r.get(0))
            .unwrap();
        assert_eq!(entry, expected);
    }
}

#[test]
fn device_wake_reuses_registration_and_diagnostics_never_advance() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let server = Server::start(dir);
    let json = |method: &str, url: &str, payload: &str| {
        let (headers, body) = server.send(method, url, payload);
        assert!(headers.starts_with("http/1.1 200"), "{headers}");
        assert!(
            body.len()
                <= if url == "/api/register_frame" {
                    512
                } else {
                    1024
                }
        );
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()
    };
    let register = |device: &str| {
        json("POST","/api/register_frame",&serde_json::json!({
        "device_id":device,"name":"Kitchen","properties":{"model":"test","capabilities":{"display_type":"epaper"}}
    }).to_string())
    };
    assert_eq!(register("001")["playlist_count"], 3);
    assert_eq!(register("001")["show_welcome"], false);
    let settings = json("GET", "/api/settings?device_id=001&type=compressed", "");
    assert_eq!(settings["sleep_interval"], 5.0);
    assert_eq!(settings["current_photo_id"], serde_json::Value::Null);
    assert_eq!(settings["playlist_count"], 3);
    server.image("001", "compressed", 7);
    json(
        "POST",
        "/api/diagnostic",
        r#"{"device_id":"001","battery_level":70,"next_wake":"2027-01-01T03:00:00+02:00"}"#,
    );
    let db = Connection::open(dir.join("trial.db")).unwrap();
    let info: (f64, String, i64) = db
        .query_row(
            "SELECT battery_level,next_wake_time,current_photo_id FROM photo_frame WHERE id='001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(info, (70.0, "2027-01-01 01:00:00".into(), 7));
    assert_eq!(register("002")["show_welcome"], true);
    db.execute_batch(
        "CREATE TRIGGER no_rewrite BEFORE UPDATE OF model ON photo_frame
        BEGIN SELECT RAISE(ABORT,'unexpected registration rewrite'); END;",
    )
    .unwrap();
    register("002");
    let settings = json("GET", "/api/settings?device_id=002", "");
    assert_eq!(settings["sleep_interval"], 30.0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM playlist", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM pfa_playback", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(
        server
            .request("GET", "/api/settings?device_id=missing")
            .0
            .contains("404")
    );
    assert!(
        server
            .request("GET", "/api/current_photo?device_id=001")
            .1
            .starts_with(&[255, 216])
    );
}

#[test]
fn validated_profile_preview_resend_and_shuffle() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fixture(dir);
    let db = Connection::open(dir.join("trial.db")).unwrap();
    db.execute_batch("UPDATE photo_frame SET shuffle_enabled=1 WHERE id='001';UPDATE photo SET filename='red.png' WHERE id=8").unwrap();
    let server = Server::start(dir);
    let options = r##"{"revision":0,"type":"epaper","tokens":true,"palette":"#101010,#c5c5c5,#bbbb11,#9e1111,#112299,#227733","dither":"nearest"}"##;
    let save = "/api/frames/001/render-settings";
    assert!(server.send("PUT", save, options).0.contains("200"));
    assert!(server.send("PUT", save, options).0.contains("409"));
    let (_, preview) = server.send(
        "POST",
        "/api/frames/001/render-preview",
        r#"{"photo_id":7,"type":"epaper"}"#,
    );
    assert_eq!(
        image::load_from_memory(&preview)
            .unwrap()
            .to_rgb8()
            .get_pixel(0, 0)
            .0,
        [158, 17, 17]
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM pfa_playback", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let url = "/api/next_photo?device_id=001&type=epaper";
    let token = || {
        server
            .request("GET", url)
            .0
            .lines()
            .find(|s| s.starts_with("x-photo-id: r2-"))
            .unwrap()
            .to_owned()
    };
    let old = token();
    assert_eq!(token(), old);
    assert!(
        server
            .send("POST", "/api/frames/001/resend", "{}")
            .0
            .contains("202")
    );
    assert_ne!(token(), old);
    let mut seen = std::collections::HashSet::new();
    for _ in 0..3 {
        token();
        seen.insert(
            db.query_row("SELECT entry_id FROM pfa_playback", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        );
        db.execute("UPDATE pfa_playback SET offered_ms=0", [])
            .unwrap();
    }
    assert_eq!(seen.len(), 3);
}

fn photo_id(headers: &str) -> String {
    let line = headers.lines().find(|s| s.starts_with("x-photo-id: "));
    line.unwrap().to_owned()
}

#[test]
fn unreadable_photo_is_skipped_after_three_failures_and_returns_once_repaired() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let db = Connection::open(dir.join("trial.db")).unwrap();
    db.execute("DELETE FROM playlist_entry WHERE id=14", [])
        .unwrap();
    let server = Server::start(dir);
    let url = "/api/next_photo?device_id=001&type=epaper";
    let wake = || {
        db.execute("UPDATE pfa_playback SET offered_ms=0", [])
            .unwrap();
        server.request("GET", url)
    };
    server.image("001", "epaper", 7);
    for _ in 0..3 {
        assert!(wake().0.starts_with("http/1.1 503"));
    }
    let (headers, body) = wake();
    assert!(headers.starts_with("http/1.1 200"), "{headers}");
    assert!(body.iter().all(|b| *b == 0x66));
    RgbImage::from_pixel(3, 4, Rgb([0, 0, 255]))
        .save(dir.join("uploads/broken.png"))
        .unwrap();
    assert!(wake().1.iter().all(|b| *b == 0xdd));

    // With nothing readable left, keep the picture on the wall instead of
    // replacing it with the welcome screen.
    fs::remove_dir_all(dir.join("uploads")).unwrap();
    for _ in 0..8 {
        assert!(wake().0.starts_with("http/1.1 503"));
    }
}

#[test]
fn replaced_pixels_under_one_photo_id_change_the_token() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let server = Server::start(dir);
    let before = photo_id(&server.image("001", "epaper", 7).0);
    assert_eq!(photo_id(&server.image("001", "epaper", 7).0), before);
    RgbImage::from_pixel(3, 4, Rgb([0, 255, 0]))
        .save(dir.join("uploads/red.png"))
        .unwrap();
    assert_ne!(photo_id(&server.image("001", "epaper", 7).0), before);
    let resend = || server.send("POST", "/api/frames/001/resend", "{}").0;
    assert!(resend().contains("202"));
    let db = Connection::open(dir.join("trial.db")).unwrap();
    db.execute("UPDATE pfa_settings SET config='{\"tokens\":false}'", [])
        .unwrap();
    assert!(resend().contains("409"));
    let (headers, _) = server.request("GET", "/api/next_photo?device_id=001&type=epaper");
    assert!(headers.contains("x-photo-id: 7"));
}
