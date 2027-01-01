//! Provider fixtures intercept the built reqwest request before any I/O.
use super::*;
use chrono::{Datelike, Local};
use http::Error;
use image::{Rgb, RgbImage};
use serde_json::json;
use std::cell::Cell;

fn instant() -> DateTime<Utc> {
    "2024-02-29T12:00:00Z".parse().unwrap()
}
fn response(value: Value) -> Result<Vec<u8>, Error> {
    Ok(serde_json::to_vec(&value).unwrap())
}
fn fixture() -> Result<Vec<u8>, Error> {
    let page = RgbImage::from_fn(60, 180, |_, y| {
        if y < 12 || (90..101).contains(&y) {
            Rgb([255, 0, 0])
        } else {
            Rgb([30, 80, 180])
        }
    });
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&page)
        .unwrap();
    Ok(bytes)
}
fn render(id: &str, snapshot: &Snapshot) {
    let json = serde_json::to_string(snapshot).unwrap();
    assert!(!json.contains("test-private"));
    let mut stored: Snapshot = serde_json::from_str(&json).unwrap();
    stored.asset = snapshot.asset.clone();
    for wide in [false, true] {
        let (jpeg, mask) = stored.render_with_mask(wide).unwrap();
        let has_text = !matches!(id, "front_pages" | "immich");
        assert_eq!(mask.contains(&255), has_text);
        if matches!(id, "apod" | "unsplash") {
            assert!(mask.rows().take(800).all(|mut row| row.all(|p| p.0 == [0])));
        }
        let rgb = image::load_from_memory(&jpeg).unwrap().into_rgb8();
        assert_eq!(rgb.dimensions(), mask.dimensions());
        assert_eq!(
            rgb.dimensions(),
            if wide { (1600, 1200) } else { (1200, 1600) }
        );
        assert!(
            rgb.pixels()
                .any(|p| p[0].abs_diff(rgb.get_pixel(0, 0)[0]) > 60),
            "{id} generated an empty image"
        );
    }
}

#[test]
fn clock_dst_and_day_boundary() {
    for (utc, expected, date) in [
        ("2024-03-10T04:59:00Z", "23:59", "Saturday, March 9"),
        ("2024-03-10T06:59:00Z", "01:59", "Sunday, March 10"),
        ("2024-03-10T07:00:00Z", "03:00", "Sunday, March 10"),
        ("2024-11-03T05:30:00Z", "01:30", "Sunday, November 3"),
        ("2024-11-03T06:30:00Z", "01:30", "Sunday, November 3"),
    ] {
        let clock = collect(
            "clock",
            &json!({"timezone":"America/New_York"}),
            utc.parse().unwrap(),
            &|_, _| panic!(),
        )
        .unwrap();
        let v = serde_json::to_value(&clock).unwrap();
        assert_eq!(v["content"]["Clock"]["time"], expected);
        assert_eq!(v["content"]["Clock"]["date"], date);
        if expected == "03:00" {
            render("clock", &clock);
        }
    }
}

#[test]
fn front_page_keeps_masthead_on_previous_day() {
    let today = instant().with_timezone(&Local).date_naive();
    let first = Cell::new(true);
    let snap = collect(
        "front_pages",
        &json!({"custom_code":" ca_lat "}),
        instant(),
        &|req, _| {
            let day = if first.get() {
                today
            } else {
                today.pred_opt().unwrap()
            }
            .day();
            assert_eq!(req.url().path(), format!("/dfp/jpg{day}/lg/CA_LAT.jpg"));
            if first.replace(false) {
                return Err(Error::Status(404));
            }
            fixture()
        },
    )
    .unwrap();
    let page = image::load_from_memory(&snap.render(false).unwrap())
        .unwrap()
        .into_rgb8();
    assert!(page.get_pixel(50, 15)[0] > 200);
    assert!(page.get_pixel(50, 1500)[0] < 60);
    render("front_pages", &snap);
}

#[test]
fn immich_filters_assets_authenticates_and_supports_heif() {
    for source in ["album", "person", "random"] {
        let cfg = json!({"server_url":"frame.invalid:2283","api_key":"test-private","source_type":source,"source_id":"example"});
        let preview = Cell::new(false);
        let snap = collect("immich", &cfg, instant(), &|req, _| {
            assert_eq!(req.headers()["x-api-key"], "test-private");
            match req.url().path() {
                "/api/albums" => {
                    assert_eq!(source, "random");
                    response(json!([{"id":"empty","assetCount":0},{"id":"example","assetCount":2}]))
                }
                "/api/albums/example" => response(
                    json!({"assets":[{"id":"video","type":"VIDEO"},{"id":"img","type":"IMAGE"}]}),
                ),
                "/api/search/metadata" => {
                    assert_eq!(source, "person");
                    assert_eq!(req.method(), "POST");
                    let body: Value =
                        serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
                    assert_eq!(body["personIds"][0], "example");
                    response(json!({"assets":{"items":[{"id":"img"}]}}))
                }
                "/api/assets/img/original" => Ok(include_bytes!("fixture.heic").to_vec()),
                "/api/assets/img/thumbnail" => {
                    assert_eq!(req.url().query(), Some("size=preview"));
                    preview.set(true);
                    fixture()
                }
                path => panic!("Unexpected {path}"),
            }
        })
        .unwrap();
        assert_eq!(preview.get(), !cfg!(feature = "libheif-rs"));
        if source == "person" {
            render("immich", &snap);
        }
        assert!(collect("immich", &cfg, instant(), &|_, _| response(json!([]))).is_err());
    }
}

#[test]
fn apod_skips_video_and_falls_back_to_standard_image() {
    assert!(
        collect("nasa_apod", &json!({}), instant(), &|_, _| response(
            json!({"media_type":"video"})
        ))
        .is_err()
    );
    for show in ["yes", "no"] {
        let calls = Cell::new(0);
        let snap = collect(
            "nasa_apod",
            &json!({"api_key":"test-private","show_explanation":show}),
            instant(),
            &|req, _| {
                calls.set(calls.get() + 1);
                match req.url().path() {
                    "/planetary/apod" => response(json!({
                        "title":"Galaxy <A>","copyright":"Sky & Sea","date":"2024-02-29",
                        "explanation":"Long explanation ".repeat(70),
                        "hdurl":"https://apod.invalid/hd","url":"https://apod.invalid/sd"
                    })),
                    "/hd" => Err(Error::Status(404)),
                    "/sd" => fixture(),
                    _ => panic!(),
                }
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 3);
        let Content::Photo(photos::Photo::Nasa {
            title,
            credit,
            explanation,
        }) = &snap.content
        else {
            panic!()
        };
        assert_eq!(title, "Galaxy <A>");
        assert_eq!(credit, "2024-02-29   ·   © Sky & Sea");
        assert_eq!(explanation.is_empty(), show == "no");
        if show == "yes" {
            render("apod", &snap);
        }
    }
}

#[test]
fn headlines_long_title_missing_fields_and_empty_response() {
    let cfg = json!({"api_key":"test-private","num_headlines":"8"});
    let snap = collect("news_headlines", &cfg, instant(), &|req, _| {
        assert_eq!(req.headers()["X-Api-Key"], "test-private");
        assert!(req.url().query().unwrap().contains("pageSize=8"));
        response(json!({"articles":[
            {"title":"<image href='file:///missing'/> & more ".repeat(50)},
            {"source":{"name":"The Times"},"title":"Second item"},{}
        ]}))
    })
    .unwrap();
    render("headlines", &snap);
    assert!(
        collect("news_headlines", &cfg, instant(), &|_, _| response(
            json!({"articles":[]})
        ))
        .is_err()
    );
}

#[test]
fn graphql_order_and_redacted_error() {
    let cfg = json!({"access_token":"test-private","theme":"orange"});
    let snap = collect("product_hunt", &cfg, instant(), &|req, _| {
        assert_eq!(req.headers()["Authorization"], "Bearer test-private");
        let body: Value = serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(text(&body["query"]).contains("order: VOTES"));
        assert_eq!(body["variables"]["first"], 8);
        response(json!({"data":{"posts":{"edges":[
            {"node":{"name":"First","votesCount":22,"tagline":"A test product",
                "topics":{"edges":[{"node":{"name":"Open Source"}}]}}},
            {"node":{"name":"Second","votesCount":2}}
        ]}}}))
    })
    .unwrap();
    let v = serde_json::to_value(&snap).unwrap();
    assert_eq!(v["content"]["Board"]["rows"][0]["Product"]["name"], "First");
    render("products", &snap);
    let err = collect("product_hunt", &cfg, instant(), &|_, _| {
        response(json!({"errors":[{"message":"test-private"}]}))
    })
    .err()
    .unwrap();
    assert!(!err.contains("test-private"));
}

#[test]
fn scheduled_live_final_and_off_day() {
    let events: Vec<_> = ["pre","in","post"].into_iter().map(|state| json!({
        "status":{"type":{"state":state,"shortDetail":"18:30"}},
        "competitions":[{"competitors":[
            {"homeAway":"home","team":{"abbreviation":"BOS","shortDisplayName":"Celtics"},"score":"77","winner":true},
            {"homeAway":"away","team":{"abbreviation":"PHI","shortDisplayName":"76ers"},"score":"46"}
        ]}]
    })).collect();
    let snap = collect("sports_scores", &json!({}), instant(), &|req, _| {
        assert!(req.url().path().ends_with("/basketball/nba/scoreboard"));
        response(json!({"events":events}))
    })
    .unwrap();
    let v = serde_json::to_value(&snap).unwrap();
    for (i, state) in ["pre", "in", "post"].iter().enumerate() {
        assert_eq!(v["content"]["Board"]["rows"][i]["Game"]["state"], *state);
    }
    render("scores", &snap);
    let off = collect("sports_scores", &json!({}), instant(), &|_, _| {
        response(json!({"events":[]}))
    })
    .unwrap();
    render("off", &off);
}

#[test]
fn history_leap_day_unicode_and_order() {
    let snap = collect(
        "this_day_in_history",
        &json!({"theme":"sepia"}),
        instant(),
        &|req, _| {
            assert!(req.url().path().ends_with("/2/29"));
            response(json!({"events":[
                {"year":2000,"text":"L’année à Zürich – Καλημέρα κόσμε ".repeat(100)},
                {"year":1800,"text":"Événement".repeat(160)}
            ]}))
        },
    )
    .unwrap();
    let v = serde_json::to_value(&snap).unwrap();
    assert_eq!(v["content"]["Board"]["rows"][0]["Event"]["year"], 1800);
    render("history", &snap);
}

#[test]
fn unsplash_attributes_and_tracks_once_without_forwarding_key() {
    let cfg = json!({"api_key":"test-private","query":"lake","orientation":"any"});
    let tracked = Cell::new(0);
    for host in ["api.unsplash.com", "attacker.invalid"] {
        let snap = collect(
            "unsplash",
            &cfg,
            instant(),
            &|req, _| match req.url().path() {
                "/photos/random" => {
                    assert!(!req.url().query().unwrap().contains("orientation"));
                    response(json!([{
                        "user":{"name":"Lake Studio"},
                        "links":{"download_location":format!("https://{host}/track")},
                        "urls":{"full":"https://images.unsplash.com/photo"}
                    }]))
                }
                "/track" => {
                    assert_eq!(req.url().host_str(), Some("api.unsplash.com"));
                    assert_eq!(req.headers()["Authorization"], "Client-ID test-private");
                    tracked.set(tracked.get() + 1);
                    Err(Error::Request)
                }
                "/photo" => {
                    assert!(!req.headers().contains_key("Authorization"));
                    fixture()
                }
                _ => panic!(),
            },
        )
        .unwrap();
        assert!(
            serde_json::to_string(&snap)
                .unwrap()
                .contains("Lake Studio")
        );
        if host == "api.unsplash.com" {
            render("unsplash", &snap);
        }
    }
    assert_eq!(tracked.get(), 1);
}

#[test]
fn weather_coordinates_grouping_local_midnight_and_units() {
    for (unit, temp, speed) in [
        ("metric", "23°C", "3 m/s"),
        ("imperial", "23°F", "3 mph"),
        ("standard", "23K", "3 m/s"),
    ] {
        let config = json!({"api_key":"test-private","units":unit,"location":"51.5, -0.1"});
        let snap=collect("weather_dashboard",&config,instant(),&|req,_|{
            let q=req.url().query().unwrap();
            assert!(q.contains(&format!("units={unit}")));
            assert!(q.contains("lat=51.5") && q.contains("lon=-0.1"));
            if req.url().path().ends_with("weather"){
                return response(json!({
                    "name":"London","main":{"temp":23,"feels_like":25,"humidity":78,"pressure":1009},
                    "visibility":5300,"timezone":3600,
                    "weather":[{"description":"Clear sky","icon":"01d"}],"wind":{"speed":3}
                }))
            }
            assert!(q.contains("cnt=40"));
            let slots:Vec<_>=[
                (10,14,"01d"),(11,8,"02n"),(18,16,"10d"),(36,13,"11d"),
                (60,17,"13d"),(84,18,"03d"),(108,14,"01d")
            ].into_iter().map(|(hour,n,icon)|json!({
                "dt":instant().timestamp()+hour*3600,"main":{"temp":n},"weather":[{"icon":icon}]
            })).collect();
            response(json!({"list":slots}))
        }).unwrap();
        let Content::Weather(w) = &snap.content else {
            panic!()
        };
        assert_eq!(w.temperature, temp);
        assert_eq!(w.stats[1], speed);
        assert_eq!(w.stats[3], "5.3 km");
        assert_eq!(w.days.len(), 5);
        assert_eq!(w.days[0].weekday, "Fri");
        assert_eq!(w.days[0].icon, "10d");
        if unit == "metric" {
            assert_eq!(w.days[0].low, "8°C");
            assert_eq!(w.days[0].high, "16°C");
            render("weather", &snap);
        }
    }
}

#[test]
fn failures_never_publish_or_echo_provider_bodies() {
    for (id, config) in [
        ("clock", json!({"theme":false})),
        ("front_pages", json!({})),
        (
            "immich",
            json!({"server_url":"frame.invalid","api_key":"test-private"}),
        ),
        ("nasa_apod", json!({"api_key":"test-private"})),
        ("news_headlines", json!({"api_key":"test-private"})),
        ("product_hunt", json!({"access_token":"test-private"})),
        ("sports_scores", json!({})),
        ("this_day_in_history", json!({})),
        ("unsplash", json!({"api_key":"test-private","query":"lake"})),
        ("weather_dashboard", json!({"api_key":"test-private"})),
    ] {
        let result = collect(id, &config, instant(), &|_, _| Err(Error::RateLimited(30)));
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{id} produced a snapshot on failure"));
        assert!(!err.contains("test-private"));
        if id != "clock" {
            assert!(err.contains("30 seconds"));
        }
    }
}

#[test]
fn stale_revision_is_rejected_before_rendering() {
    let mut snapshot = collect("clock", &json!({}), instant(), &|_, _| panic!()).unwrap();
    snapshot.revision = 0;
    assert!(snapshot.render(false).is_err());
}

#[test]
fn immich_rejects_malformed_sources_before_fetch() {
    for source in [
        json!("all"),
        json!(""),
        json!("  "),
        json!(null),
        json!(false),
    ] {
        let cfg =
            json!({"server_url":"frame.invalid","source_type":source,"api_key":"test-private"});
        assert!(
            collect("immich", &cfg, instant(), &|_, _| panic!(
                "unexpected request"
            ))
            .is_err()
        );
    }
    let cfg = json!({"server_url":"https://frame.invalid/photos///","source_type":" album ","source_id":"chosen","api_key":"test-private"});
    let snap = collect(
        "immich",
        &cfg,
        instant(),
        &|req, _| match req.url().as_str() {
            "https://frame.invalid/photos/api/albums/chosen" => {
                response(json!({"assets":[{"id":"selected"}]}))
            }
            "https://frame.invalid/photos/api/assets/selected/original" => fixture(),
            _ => panic!("Request outside the chosen album"),
        },
    )
    .unwrap();
    assert!(!snap.asset.is_empty());
    let cfg = json!({"server_url":"frame.invalid:2283/","api_key":"test-private"});
    let called = Cell::new(false);
    assert!(
        collect("immich", &cfg, instant(), &|req, _| {
            assert_eq!(req.url().as_str(), "http://frame.invalid:2283/api/albums");
            called.set(true);
            response(json!([]))
        })
        .is_err()
    );
    assert!(called.get());
}

#[test]
fn immich_rejects_malformed_servers_before_attaching_credentials() {
    for server in [
        "http://",
        "https://",
        "https:/frame.invalid",
        "http:/frame.invalid",
        "https:///frame.invalid",
        "https//frame.invalid",
        "http:frame.invalid",
        "https:",
        "http:",
        "frame.invalid:/photos",
        "https://frame.invalid:/photos",
        "ftp://frame.invalid",
        "//frame.invalid",
        "https://user@frame.invalid",
        "http://frame.invalid?x=y",
        "https:\\frame.invalid",
        "http://frame.invalid#fragment",
    ] {
        let cfg = json!({"server_url":server,"api_key":"test-private"});
        let result = collect("immich", &cfg, instant(), &|_, _| {
            panic!("Unexpected request for {server}")
        });
        assert!(result.is_err(), "{server}");
    }
}
