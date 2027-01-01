use pfa::lan::{api, shutdown, start};
use serde_json::{Value, json};
use std::fs;

#[test]
fn offline_routes_do_not_enable_networks_or_reveal_credentials() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path();
    let path = config.join("mqtt_config.json");
    let before = json!({
        "enabled": true, "broker":"fixture.invalid","port":"1883",
        "username":"alice", "password":"synthetic", "other":{"key":"hidden"}
    });
    fs::write(&path, before.to_string()).unwrap();
    start(&config.join("unused"), config, 5010, false).unwrap();
    let (status, page) = api("GET", "/integrations", &Value::Null);
    assert_eq!(status, 200);
    assert_eq!(page["mqtt_enabled"], true);
    assert_eq!(page["mqtt_status"], "Disabled");
    assert_eq!(page["mqtt_settings"]["password"], "__set__");
    assert!(!page.to_string().contains("synthetic"));
    assert!(page["mqtt_settings"].get("other").is_none());
    assert_eq!(
        api("GET", "/api/discovery/status", &Value::Null),
        (
            200,
            json!({
                "discovery_enabled":false,"running":false,"healthy":false,"advertised":null,"port":null
            })
        )
    );
    assert_eq!(
        api("GET", "/api/discovered_frames", &Value::Null),
        (200, json!([]))
    );
    assert_eq!(api("POST", "/api/restart_discovery", &Value::Null).0, 400);
    let settings = "/api/integrations/mqtt/settings";
    let test = "/api/integrations/mqtt/test";
    let payload = json!({"password":"__set__","device_name":"Fixture"});
    assert_eq!(api("POST", test, &payload).1["success"], false);
    assert_eq!(api("POST", settings, &json!({"port":0})).0, 400);
    // A masked credential may never be sent to a different host.
    assert_eq!(
        api(
            "POST",
            settings,
            &json!({"broker":"other.invalid","password":"__set__"})
        )
        .0,
        400
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before.to_string());
    assert_eq!(
        api("POST", settings, &payload),
        (200, json!({"success":true,"status":"Disabled"}))
    );
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["password"], before["password"]);
    assert_eq!(saved["other"], before["other"]);
    assert_eq!(saved["device_name"], "Fixture");
    assert!(!config.join(".server_id").exists());
    shutdown();
    let invalid = r#"{"enabled":true,"broker":""}"#;
    let file = config.join("mqtt_config.json");
    fs::write(&file, invalid).unwrap();
    start(&config.join("unused"), config, 5010, false).unwrap();
    assert_eq!(
        api("GET", "/integrations", &json!({})).1["mqtt_status"],
        "Invalid MQTT configuration"
    );
    assert_eq!(fs::read_to_string(file).unwrap(), invalid);
    shutdown();
}
