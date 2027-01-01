use super::{discovery, mqtt};
use crate::store::playback;
use mdns_sd::{ServiceEvent, ServiceInfo};
use serde_json::{Value, json};

#[test]
fn service_records_include_legacy_identity_and_only_real_interfaces() {
    let root = tempfile::tempdir().unwrap();
    let id = discovery::identity(root.path()).unwrap();
    assert_eq!(id.len(), 8);
    assert_eq!(discovery::identity(root.path()).unwrap(), id);
    std::fs::write(root.path().join(".server_id"), "abc12345\n").unwrap();
    assert_eq!(discovery::identity(root.path()).unwrap(), "abc12345");
    let addresses = discovery::addresses(&json!(null), || {
        vec![
            ("lo0".into(), "127.0.0.1".parse().unwrap()),
            ("docker0".into(), "172.17.0.1".parse().unwrap()),
            ("en0".into(), "192.0.2.1".parse().unwrap()),
            ("en1".into(), "192.0.2.2".parse().unwrap()),
        ]
    });
    assert_eq!(addresses, "192.0.2.1,192.0.2.2");
    for config in [json!(["192.0.2.3", "::1", "bad"]), json!("bad, 192.0.2.3")] {
        assert_eq!(discovery::addresses(&config, || panic!()), "192.0.2.3");
    }
    let server = discovery::record("abc12345", 5010, &addresses).unwrap();
    assert_eq!(
        server.get_fullname(),
        "PhotoFrame-Server-abc12345._photoframe._tcp.local."
    );
    assert_eq!(server.get_hostname(), "photoframe-server-abc12345.local.");
    assert_eq!(server.get_addresses_v4().len(), 2);
    assert_eq!(server.get_port(), 5010);
    for (key, value) in [
        ("version", "1.0"),
        ("server_type", "photo_frame"),
        ("server_id", "abc12345"),
        ("server_ip", "192.0.2.1"),
        ("server_ips", &addresses),
        ("server_port", "5010"),
    ] {
        assert_eq!(server.get_property_val_str(key), Some(value));
    }
    let mut frames = discovery::Frames::default();
    frames.event(ServiceEvent::ServiceResolved(Box::new(
        server.as_resolved_service(),
    )));
    assert_eq!(frames.list(), json!([]));
    let frame = ServiceInfo::new(
        "_photoframe._tcp.local.",
        "unit",
        "frame.local.",
        "192.0.2.9",
        43,
        &[("device_id", "0003")][..],
    )
    .unwrap();
    let name = frame.get_fullname().to_owned();
    frames.event(ServiceEvent::ServiceResolved(Box::new(
        frame.as_resolved_service(),
    )));
    let list = frames.list();
    assert_eq!(list[0]["device_id"], "0003");
    assert_eq!(list[0]["ip"], "192.0.2.9");
    assert_eq!(list[0]["status"], "online");
    frames.event(ServiceEvent::ServiceRemoved(
        "_photoframe._tcp.local.".into(),
        name,
    ));
    assert_eq!(frames.list(), json!([]));
}

#[test]
fn home_assistant_commands_and_snapshots_preserve_shared_albums() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("test.db");
    playback::init(&file).unwrap();
    let db = playback::open_trial(&file).unwrap();
    db.execute_batch(r#"
        INSERT INTO playlist(id,name) VALUES(1,'Trip'),(2,'News');
        INSERT INTO photo(id,filename,heading,media_type) VALUES(2,'a.jpg','A','photo'),(5,'b.png',null,'photo'),(7,'clip.mp4',null,'video');
        INSERT INTO playlist_entry(id,playlist_id,photo_id,"order") VALUES(22,1,2,1),(25,1,5,2),(26,1,7,3),(27,2,2,1);
        INSERT INTO photo_frame(id,name,playlist_id,current_photo_id,last_wake_time,sleep_interval) VALUES('001','Study',1,2,datetime('now'),5),('002','Hall',1,2,null,5);
        CREATE TRIGGER no_updates BEFORE UPDATE ON playlist_entry BEGIN SELECT RAISE(ABORT,'order changed'); END;
        CREATE TRIGGER no_deletes BEFORE DELETE ON playlist_entry BEGIN SELECT RAISE(ABORT,'membership lost'); END;
        CREATE TRIGGER no_inserts BEFORE INSERT ON playlist_entry BEGIN SELECT RAISE(ABORT,'membership added'); END;
    "#).unwrap();
    let send =
        |suffix: &str, value: &str| mqtt::dispatch(&db, &format!("frame/001/{suffix}"), value);
    assert!(send("next_up/set", "clip.mp4").is_err());
    assert!(send("shuffle/set", "unknown").is_err());
    assert!(send("sleep_interval/set", "0").is_err());
    send("deep_sleep/set", "true").unwrap();
    send("shuffle/set", "true").unwrap();
    send("sleep_interval/set", "23").unwrap();
    send("next_up/set", "b.png").unwrap();
    assert_eq!(
        playback::frame(&db, "001")
            .unwrap()
            .select(&db, 0)
            .unwrap()
            .unwrap()
            .photo,
        5
    );
    let messages = mqtt::snapshot(&db, "Test Server").unwrap();
    let payload = |topic: &str| serde_json::from_str::<Value>(&messages[topic]).unwrap();
    let state = payload("frame/001/state");
    assert_eq!(state["shuffle_enabled"], "true");
    assert_eq!(state["deep_sleep_enabled"], "true");
    assert_eq!(state["next_up"], "b.png");
    assert_eq!(state["sleep_interval"], "23");
    assert_eq!(messages["frame/001/playlist_state"], "--Select Playlist--");
    assert_eq!(messages["frame/002/power/state"], "OFF");
    assert_eq!(payload("frame/001/attributes")["playlist_length"], 2);
    assert_eq!(
        payload("homeassistant/select/photo_frame/photo_select/config")["device"]["name"],
        "Test Server"
    );
    for route in [
        "switch/photo_frame/001_deep_sleep",
        "switch/photo_frame/001_shuffle",
        "sensor/photo_frame/001_last_wake",
        "sensor/photo_frame/001_next_wake",
        "select/photo_frame/001_playlist",
        "select/photo_frame/001_next_up",
        "number/photo_frame/001_sleep_interval",
        "sensor/photo_frame/001_notification",
    ] {
        let cfg = payload(&format!("homeassistant/{route}/config"));
        assert_eq!(
            cfg["unique_id"],
            format!("frame_{}", route.rsplit('/').next().unwrap())
        );
        assert_eq!(cfg["device"]["identifiers"], json!(["frame_001"]));
    }
    let photos = payload("homeassistant/select/photo_frame/001_next_up/config");
    assert_eq!(photos["options"], json!(["a.jpg", "b.png"]));
    assert_eq!(photos["command_topic"], "frame/001/next_up/set");
    assert_eq!(
        send("apply_playlist/set", "News [2]").unwrap().unwrap(),
        (
            "frame/001/notification".to_owned(),
            "Applied playlist: News".to_owned()
        )
    );
    assert_eq!(playback::frame(&db, "001").unwrap().playlist, Some(2));
    send("apply_playlist/set", "--None--").unwrap();
    assert_eq!(playback::frame(&db, "001").unwrap().playlist, None);
    assert_eq!(playback::frame(&db, "002").unwrap().playlist, Some(1));
    send("apply_playlist/set", "Trip [1]").unwrap();
    db.execute(
        "UPDATE photo_frame SET frame_type='virtual' WHERE id='001'",
        [],
    )
    .unwrap();
    send("next_up/set", "b.png").unwrap();
    assert_eq!(
        db.query_row(
            "SELECT current_photo_id FROM photo_frame WHERE id='001'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        5
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pfa_history WHERE frame_id='001'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    send("apply_playlist/set", "--None--").unwrap();
    let private = playback::frame(&db, "001").unwrap().playlist.unwrap();
    assert_ne!(private, 1);
    assert_eq!(playback::frame(&db, "002").unwrap().playlist, Some(1));
}

#[test]
fn retained_reconnect_replays_state_and_tombstones_removed_topics() {
    use rumqttc::{AsyncClient, MqttOptions, Request};
    use std::collections::BTreeMap;
    // Inspect the rumqttc request queue directly, without ever polling its sockets.
    let (client, mut events) =
        AsyncClient::new(MqttOptions::new("test", "fixture.invalid", 1883), 16);
    let state = "frame/004/state";
    let removed = "homeassistant/select/photo_frame/001_playlist/config";
    let previous = BTreeMap::from([(state.into(), "{}".into()), (removed.into(), "{}".into())]);
    let current = BTreeMap::from([(state.into(), "{}".into())]);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let note = Some(("frame/004/notification".into(), "Cleared playlist".into()));
    rt.block_on(mqtt::publish_snapshot(
        &client, &previous, &current, true, note,
    ))
    .unwrap();
    events.clean();
    assert!(events.network.is_none());
    let messages = events
        .pending
        .drain(..)
        .map(|request| {
            let Request::Publish(p) = request else {
                panic!("unexpected request")
            };
            (p.topic, p.retain, p.payload.to_vec())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        messages,
        vec![
            (removed.into(), true, vec![]),
            (state.into(), true, b"{}".to_vec()),
            (
                "frame/004/notification".into(),
                false,
                b"Cleared playlist".to_vec()
            ),
        ]
    );
    rt.block_on(mqtt::publish_snapshot(
        &client, &current, &current, false, None,
    ))
    .unwrap();
    events.clean();
    assert!(events.pending.is_empty());
}
