use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

struct Server(Child, tempfile::TempDir, String);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn start() -> Server {
    start_with(json!({}))
}
fn start_with(settings: Value) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(config.join("server_settings.json"), settings.to_string()).unwrap();
    let db = dir.path().join("test.db");
    assert!(
        Command::new(env!("CARGO_BIN_EXE_pfa"))
            .args(["init", "--output"])
            .arg(&db)
            .status()
            .unwrap()
            .success()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_pfa"))
        .args(["serve", "--db"])
        .arg(db)
        .arg("--uploads")
        .arg(dir.path())
        .args(["--port", "0", "--config"])
        .arg(config)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let url = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    Server(child, dir, url)
}
/// Retired controls stay gone and every inline script parses.
fn check_page(path: &str, html: &str) {
    assert!(html.to_lowercase().contains("<html"), "{path}");
    for retired in [
        "peek_next",
        "install-playwright",
        "id=\"colorMap\"",
        "id=\"networkLocationForm\"",
        "id=\"playwrightRow\"",
        "video/*",
    ] {
        assert!(!html.contains(retired), "{path}: {retired}");
    }
    for part in html.split("<script").skip(1) {
        let (_, script) = part.split_once('>').unwrap();
        let (script, _) = script.split_once("</script>").unwrap();
        if script.trim().is_empty() {
            continue;
        }
        let file = tempfile::Builder::new().suffix(".js").tempfile().unwrap();
        std::fs::write(file.path(), script).unwrap();
        // CI has Node. Skip only the syntax check on a machine without it.
        let Ok(out) = Command::new("node")
            .arg("--check")
            .arg(file.path())
            .output()
        else {
            eprintln!("node is not installed, skipping the script syntax check");
            return;
        };
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{path}: {err}");
    }
}
#[test]
fn manage_library_and_playlist() {
    let Server(_, ref dir, ref u) = start();
    let c = Client::new();
    let post = |p: &str, v: Value| c.post(format!("{u}{p}")).json(&v).send().unwrap();
    assert_eq!(
        post(
            "/manage_frames",
            json!({"device_id":"demo","name":"Demo","frame_type":"virtual"})
        )
        .status(),
        200
    );
    let r = post("/api/custom-playlists", json!({"name":"Wall"}));
    assert_eq!(r.status(), 201);
    let pid = r.json::<Value>().unwrap()["id"].clone();
    assert!(
        c.put(format!("{u}/api/frames/demo/playlist"))
            .json(&json!({"playlist_id":pid}))
            .send()
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        post("/api/gallery/add", json!({"image":"AAAA"})).status(),
        415
    );
    let mut pic = image::RgbImage::new(40, 50);
    pic.put_pixel(10, 10, image::Rgb([255, 0, 0]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    pic.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    use base64::Engine;
    for _ in 0..2 {
        let photo = post(
            "/api/gallery/add",
            json!({"image":base64::engine::general_purpose::STANDARD.encode(bytes.get_ref())}),
        )
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .unwrap();
        assert!(
            dir.path()
                .join(photo["filename"].as_str().unwrap())
                .exists()
        );
    }
    let path = format!("/api/custom-playlists/{pid}/entries");
    let r = post(&path, json!({"photo_ids":[1,2]}))
        .json::<Value>()
        .unwrap();
    assert_eq!(r["added_count"], 2);
    assert_eq!(
        post(
            &format!("{path}/reorder"),
            json!({"entries":[{"id":1},{"id":1}]})
        )
        .status(),
        400
    );
    assert_eq!(
        post(
            &format!("{path}/reorder"),
            json!({"entries":[{"id":2},{"id":1}]})
        )
        .status(),
        200
    );
    for p in [
        "/manage_frames",
        "/plugins",
        "/integrations",
        "/info",
        "/playlists",
        "/playlists/1/edit",
        "/frames/demo/settings",
        "/frames/demo/playlist",
        "/upload",
        "/frame/demo",
        "/api/frame/demo/status",
        "/api/frame/demo/next",
        "/api/frame/demo/prev",
        "/api/photos",
        "/frames/demo/preview",
    ] {
        let r = c.get(format!("{u}{p}")).send().unwrap();
        assert_eq!(r.status(), 200, "{p}");
        let html = r
            .headers()
            .get("content-type")
            .is_some_and(|t| t.to_str().unwrap().starts_with("text/html"));
        let body = r.bytes().unwrap();
        assert!(!body.is_empty());
        if html {
            check_page(p, std::str::from_utf8(&body).unwrap());
        }
    }
    assert_eq!(
        c.get(format!("{u}/api/network/locations"))
            .send()
            .unwrap()
            .status(),
        410
    );
    assert_eq!(
        c.delete(format!("{u}/api/photos/1"))
            .send()
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.delete(format!("{u}/api/frames/demo/delete"))
            .send()
            .unwrap()
            .status(),
        200
    );
}
#[test]
fn saving_a_playlist_keeps_entries_and_is_all_or_nothing() {
    let Server(_, ref dir, ref u) = start();
    let c = Client::new();
    let db = rusqlite::Connection::open(dir.path().join("test.db")).unwrap();
    db.execute_batch("INSERT INTO playlist(id,name) VALUES(5,'Wall');
        INSERT INTO photo(id,filename) VALUES(1,'a.jpg'),(2,'b.jpg'),(3,'c.jpg');
        INSERT INTO photo(id,filename,media_type) VALUES(4,'old.mp4','video');
        INSERT INTO playlist_entry(id,playlist_id,photo_id,\"order\") VALUES(11,5,1,0),(12,5,2,1),(13,5,1,2),(14,5,4,3);
        INSERT INTO photo_frame(id,name,playlist_id) VALUES('hall','Hall',5);
        INSERT INTO pfa_settings(frame_id) VALUES('hall');").unwrap();
    let save = |photos: Value| {
        c.put(format!("{u}/api/custom-playlists/5/entries"))
            .json(&json!({"photo_ids":photos}))
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    let list = || {
        db.prepare("SELECT id FROM playlist_entry WHERE playlist_id=5 AND photo_id<4 ORDER BY \"order\",id")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    };
    let pending = || {
        db.query_row("SELECT pending FROM pfa_settings", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .unwrap()
    };
    // Reordering and duplicates keep their entries. The head did not move.
    assert_eq!(save(json!([1, 1, 2])), 200);
    assert_eq!((list(), pending()), (vec![11, 13, 12], None));
    // A bad photo or a malformed list changes nothing.
    assert_ne!(save(json!([2, 999])), 200);
    assert_eq!(save(json!("all")), 400);
    assert_eq!(list(), [11, 13, 12]);
    // A photo moved to the top is shown next.
    assert_eq!(save(json!([2, 1, 1])), 200);
    assert_eq!((list(), pending()), (vec![12, 11, 13], Some(12)));
    // Removing the top photo does not send frames back to the start.
    assert_eq!(save(json!([1, 1])), 200);
    assert_eq!((list(), pending()), (vec![11, 13], None));
    assert_eq!(save(json!([1, 1, 3])), 200);
    assert_eq!(list()[..2], [11, 13]);
    assert_eq!(save(json!([])), 200);
    assert!(list().is_empty());
    let videos: i64 = db
        .query_row("SELECT count(*) FROM playlist_entry WHERE id=14", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(videos, 1);
}
#[test]
fn plugin_lifecycle() {
    let Server(_, ref dir, ref u) = start();
    let c = Client::new();
    let base = format!("{u}/api/plugins/instances");
    let list = c
        .get(format!("{u}/api/plugins/available"))
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 9);
    let inst = c
        .post(&base)
        .json(&json!({"plugin_id":"clock","name":"Test clock","config":{"timezone":"UTC"}}))
        .send()
        .unwrap();
    assert_eq!(inst.status(), 201);
    let first = inst.json::<Value>().unwrap();
    let one = format!("{base}/1");
    assert_eq!(
        c.put(&one)
            .json(&json!({"cron":"60 * * * *"}))
            .send()
            .unwrap()
            .status(),
        400
    );
    assert!(
        c.post(format!("{one}/run"))
            .send()
            .unwrap()
            .status()
            .is_success()
    );
    let mut done = false;
    for _ in 0..100 {
        let v = c.get(&one).send().unwrap().json::<Value>().unwrap();
        if v["last_run_ok"] == true {
            assert_eq!(v["photo_id"], first["photo_id"]);
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(done);
    let data =
        json!({"plugin_id":"nasa_apod","name":"Test","config":{"api_key":"private-marker-107"}});
    let r = c.post(&base).json(&data).send().unwrap();
    assert_eq!(r.status(), 201);
    assert_eq!(r.json::<Value>().unwrap()["config"]["api_key"], "__set__");
    let conn = rusqlite::Connection::open(dir.path().join("test.db")).unwrap();
    let stored = || {
        conn.query_row("SELECT config FROM plugin_instance WHERE id=2", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    let old = stored();
    assert!(old.contains("fernet:") && !old.contains("private-marker"));
    assert_eq!(
        c.put(format!("{base}/2"))
            .json(&json!({"config":{"api_key":"__set__"}}))
            .send()
            .unwrap()
            .status(),
        200
    );
    assert_eq!(old, stored());
    // An instance of a plugin that 2.0 dropped can only be viewed or deleted.
    conn.execute("INSERT INTO plugin_instance(id,plugin_id,name,config,cron,enabled) VALUES(3,'immich','Old','{}','0 * * * *',1)", [])
        .unwrap();
    let old = format!("{base}/3");
    let seen = c.get(&old).send().unwrap().json::<Value>().unwrap();
    assert_eq!(seen["supported"], false);
    for action in ["run", "enable"] {
        let r = c.post(format!("{old}/{action}")).send().unwrap();
        assert_eq!(r.status(), 410, "{action}");
    }
    assert_eq!(c.delete(&old).send().unwrap().status(), 200);
    assert_eq!(c.delete(&one).send().unwrap().status(), 200);
    assert_eq!(
        c.get(format!("{u}/api/photos/1")).send().unwrap().status(),
        404
    );
}

#[test]
fn every_0_5_upload_limit_still_starts() {
    for (saved, effective) in [(20, 20), (50, 50), (500, 50)] {
        let Server(_, _, ref u) = start_with(json!({"max_upload_size":saved}));
        let html = Client::new()
            .get(format!("{u}/info"))
            .send()
            .unwrap()
            .text()
            .unwrap();
        let option = format!("<option value=\"{effective}\" selected>");
        assert!(html.contains(&option), "{saved}");
    }
}

#[test]
fn panel_options_are_saved_previewed_and_imported() {
    let Server(_, _, ref u) = start();
    let c = Client::new();
    let post = |p: &str, v: Value| {
        let r = c.post(format!("{u}{p}")).json(&v).send().unwrap();
        r.status().as_u16()
    };
    for id in ["AAAA", "BBBB"] {
        assert_eq!(
            post("/manage_frames", json!({"device_id":id,"name":id})),
            200
        );
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(30, 40, image::Rgb([255, 0, 0]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    use base64::Engine;
    let image = base64::engine::general_purpose::STANDARD.encode(png.get_ref());
    assert_eq!(post("/api/gallery/add", json!({"image":image})), 200);
    assert_eq!(
        post("/api/playlist/add", json!({"frame_id":"AAAA","photo_id":1})),
        200
    );
    let page = |id: &str| {
        let r = c.get(format!("{u}/frames/{id}/settings")).send().unwrap();
        r.text().unwrap()
    };
    assert!(page("AAAA").contains("value=\"spectra6\""));
    let form = json!({"name":"AAAA","render_options":"1","palette":"spectra6","dither":"stucki",
        "strength":"90","exposure":"10","s_curve":"20","solid":"on"});
    assert_eq!(post("/frames/AAAA/settings", form), 200);
    let read = |id: &str| {
        c.get(format!("{u}/api/frames/{id}/render-settings"))
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap()["settings"]
            .clone()
    };
    let saved = read("AAAA");
    assert_eq!(saved["palette"], "spectra6");
    assert_eq!(
        (&saved["solid"], &saved["lab"]),
        (&json!(true), &json!(false))
    );
    assert!(page("AAAA").contains("value=\"spectra6\" selected"));
    // A client that predates these controls must not reset them.
    assert_eq!(post("/frames/AAAA/settings", json!({"name":"AAAA"})), 200);
    assert_eq!(read("AAAA"), saved);
    let bad = json!({"name":"AAAA","render_options":"1","palette":"nope","dither":"stucki"});
    assert_eq!(post("/frames/AAAA/settings", bad), 400);
    assert_eq!(read("AAAA"), saved);
    assert_eq!(
        post(
            "/api/frames/BBBB/import-settings",
            json!({"source_frame_id":"AAAA"})
        ),
        200
    );
    assert_eq!(read("BBBB")["palette"], "spectra6");

    let preview = || {
        c.get(format!("{u}/frames/AAAA/preview"))
            .send()
            .unwrap()
            .bytes()
            .unwrap()
    };
    assert!(preview().starts_with(&[255, 216]));
    let wake = format!("{u}/api/next_photo?device_id=AAAA&type=epaper");
    assert_eq!(c.get(wake).send().unwrap().bytes().unwrap().len(), 960000);
    let shown = image::load_from_memory(&preview()).unwrap().to_rgb8();
    assert_eq!(shown.dimensions(), (1200, 1600));
    // Solid red is drawn in the measured red ink, not pure red.
    assert!(shown.pixels().all(|p| p.0 == [0x62, 0x20, 0x1E]));
}
