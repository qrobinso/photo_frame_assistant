use pfa::plugins::{Snapshot, catalog, generate, snapshot};
use serde_json::json;

#[test]
fn legacy_catalog_and_secrets() {
    let plugins = catalog();
    let crons = [
        ("clock", "* * * * *"),
        ("front_pages", "0 7 * * *"),
        ("immich", "0 * * * *"),
        ("nasa_apod", "0 7 * * *"),
        ("news_headlines", "0 * * * *"),
        ("product_hunt", "0 * * * *"),
        ("sports_scores", "*/15 * * * *"),
        ("this_day_in_history", "0 6 * * *"),
        ("unsplash", "0 * * * *"),
        ("weather_dashboard", "0 * * * *"),
    ];
    assert_eq!(plugins.as_array().unwrap().len(), crons.len());
    for ((id, cron), plugin) in crons.iter().zip(plugins.as_array().unwrap()) {
        assert_eq!(plugin["plugin_id"], *id);
        assert_eq!(plugin["default_cron"], *cron);
        for key in ["display_name", "description", "version"] {
            assert!(!plugin[key].as_str().unwrap().is_empty());
        }
        for (name, field) in plugin["config_schema"].as_object().unwrap() {
            if matches!(name.as_str(), "api_key" | "access_token") {
                assert_eq!(field["secret"], true);
            }
            if field["type"] == "select" {
                assert!(
                    field["options"]
                        .as_array()
                        .unwrap()
                        .contains(&field["default"])
                );
            }
        }
    }
}

#[test]
fn public_generator_and_snapshot_round_trip() {
    let clock = json!({"timezone":"America/New_York","theme":"midnight"});
    let jpeg = generate("clock", &clock).unwrap();
    assert_eq!(
        image::guess_format(&jpeg).unwrap(),
        image::ImageFormat::Jpeg
    );
    assert_eq!(
        image::load_from_memory(&jpeg)
            .unwrap()
            .to_rgb8()
            .dimensions(),
        (1200, 1600)
    );
    let frozen = snapshot("clock", &clock).unwrap();
    let stored = serde_json::to_vec(&frozen).unwrap();
    let reloaded: Snapshot = serde_json::from_slice(&stored).unwrap();
    let wide = reloaded.render(true).unwrap();
    assert_eq!(
        image::load_from_memory(&wide)
            .unwrap()
            .to_rgb8()
            .dimensions(),
        (1600, 1200)
    );
}

#[test]
fn reject_invalid_config_before_fetch_without_echoing_secrets() {
    for (id, cfg) in [
        ("unknown", json!({})),
        (
            "immich",
            json!({"api_key":"private","server_url":"localhost","source_type":"person"}),
        ),
        (
            "news_headlines",
            json!({"api_key":"private","num_headlines":"oops"}),
        ),
        ("product_hunt", json!({})),
        ("unsplash", json!({"api_key":"private"})),
        (
            "weather_dashboard",
            json!({"api_key":"private","location":"  "}),
        ),
    ] {
        assert!(!generate(id, &cfg).unwrap_err().contains("private"));
    }
}
