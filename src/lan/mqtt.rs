//! MQTT 3.1.1 bridge. Commands use the same transactions as management
//! requests. A reconnect rebuilds every retained message from SQLite.
use super::Settings;
use crate::{server, store::playback};
use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, Publish, QoS};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Builder,
    sync::{mpsc, oneshot},
    time,
};

const SELECT: &str = "--Select Playlist--";
const CLEAR: &str = "--None--";
const SUBSCRIPTIONS: [&str; 6] = [
    "frame/+/set",
    "frame/+/apply_playlist/set",
    "frame/+/next_up/set",
    "frame/+/sleep_interval/set",
    "frame/+/shuffle/set",
    "frame/+/deep_sleep/set",
];

type Notification = (String, String);
type Snapshot = BTreeMap<String, String>;

pub(super) fn dispatch(
    db: &Connection,
    topic: &str,
    payload: &str,
) -> Result<Option<Notification>, String> {
    let invalid = "Invalid MQTT command";
    let Some(rest) = topic.strip_prefix("frame/") else {
        return Err(invalid.into());
    };
    let (frame, suffix) = rest.split_once('/').ok_or(invalid)?;
    let command = |action: &str, data: Value| server::command(db, frame, action, &data);
    match suffix {
        "next_up/set" => {
            let photo:i64=db.query_row(r#"SELECT p.id FROM photo_frame f
                JOIN playlist_entry e ON f.playlist_id=e.playlist_id JOIN pfa_stills p ON p.id=e.photo_id
                WHERE f.id=? AND p.filename=? ORDER BY e."order",e.id LIMIT 1"#,
                params![frame,payload],|r|r.get(0)).map_err(|_|invalid)?;
            command("queue", json!({"photo_id":photo}))?;
        }
        "apply_playlist/set" => {
            if payload == SELECT {
                return Ok(None);
            }
            let message = if payload == CLEAR {
                command("playlist", json!({"playlist_id":null}))?;
                "Cleared playlist".into()
            } else {
                let id = payload
                    .strip_suffix(']')
                    .and_then(|p| p.rsplit_once('['))
                    .and_then(|(_, s)| s.parse::<i64>().ok())
                    .ok_or(invalid)?;
                let name: String = db
                    .query_row("SELECT name FROM playlist WHERE id=?", [id], |r| r.get(0))
                    .map_err(|_| invalid)?;
                command("playlist", json!({"playlist_id":id}))?;
                format!("Applied playlist: {name}")
            };
            return Ok(Some((format!("frame/{frame}/notification"), message)));
        }
        "sleep_interval/set" => {
            let minutes = payload
                .parse::<u16>()
                .ok()
                .filter(|n| (1..=3600).contains(n))
                .ok_or(invalid)?;
            command("sleep", json!({"sleep_interval":minutes}))?;
        }
        "shuffle/set" | "deep_sleep/set" => {
            let enabled = payload
                .to_ascii_lowercase()
                .parse::<bool>()
                .map_err(|_| invalid)?;
            command(suffix.trim_end_matches("/set"), json!({"enabled":enabled}))?;
        }
        "set" => match payload {
            "NEXT" => command("next", json!({}))?,
            "PREVIOUS" => command("prev", json!({}))?,
            "PLAY" | "PAUSE" => command("deep_sleep", json!({"enabled":payload=="PAUSE"}))?,
            _ => return Err(invalid.into()),
        },
        _ => return Err(invalid.into()),
    }
    Ok(None)
}

fn entities(
    out: &mut Snapshot,
    frame: &Value,
    id: &str,
    playlists: &[String],
    photos: &[String],
    sleep: &str,
) {
    let name = frame["name"].as_str().unwrap_or(id);
    let device = json!({"identifiers":[format!("frame_{id}")],"name":name,
        "model":frame["model"].as_str().filter(|s|!s.is_empty()).unwrap_or("Photo Frame"),"manufacturer":"Photo Frame Assistant"});
    let mut add = |component: &str, key: &str, title: &str, icon: &str, mut cfg: Value| {
        cfg["name"] = json!(format!("{name} {title}"));
        cfg["unique_id"] = json!(format!("frame_{id}_{key}"));
        cfg["device"] = device.clone();
        cfg["icon"] = json!(format!("mdi:{icon}"));
        cfg["entity_category"] = json!(if component == "sensor" {
            "diagnostic"
        } else {
            "config"
        });
        let target = match key {
            "playlist" => "playlist_state",
            "notification" => "notification",
            _ => "state",
        };
        cfg["state_topic"] = json!(format!("frame/{id}/{target}"));
        if component != "sensor" {
            let action = if key == "playlist" {
                "apply_playlist"
            } else {
                key
            };
            cfg["command_topic"] = json!(format!("frame/{id}/{action}/set"));
        }
        out.insert(
            format!("homeassistant/{component}/photo_frame/{id}_{key}/config"),
            cfg.to_string(),
        );
    };
    for (key, title, icon) in [
        ("deep_sleep", "Deep Sleep", "power-sleep"),
        ("shuffle", "Shuffle", "shuffle"),
    ] {
        add(
            "switch",
            key,
            title,
            icon,
            json!({"device_class":"switch","payload_on":"true","payload_off":"false",
            "state_on":"true","state_off":"false","value_template":format!("{{{{ value_json.{key}_enabled }}}}")}),
        );
    }
    for (key, title) in [("last_wake", "Last Wake"), ("next_wake", "Next Wake")] {
        add(
            "sensor",
            key,
            title,
            "clock-outline",
            json!({"device_class":"timestamp","value_template":format!("{{{{ value_json.{key}_time }}}}")}),
        );
    }
    add(
        "select",
        "playlist",
        "Playlist",
        "playlist-music",
        json!({"options":playlists}),
    );
    add(
        "select",
        "next_up",
        "Next Up",
        "image-plus",
        json!({"options":photos,"value_template":"{{ value_json.next_up }}"}),
    );
    add(
        "number",
        "sleep_interval",
        "Sleep Interval",
        "timer-outline",
        json!({"min":1,"max":3600,"step":1,"state":sleep,
        "unit_of_measurement":"minutes","value_template":"{{ value_json.sleep_interval }}"}),
    );
    add("sensor", "notification", "Status", "bell", json!({}));
}

pub(super) fn snapshot(
    db: &Connection,
    device_name: &str,
) -> Result<Snapshot, Box<dyn std::error::Error>> {
    // A coherent read transaction ends before any network operations.
    let tx = db.unchecked_transaction()?;
    let mut out = Snapshot::new();
    let all = tx
        .prepare("SELECT filename FROM pfa_stills ORDER BY id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    out.insert("homeassistant/select/photo_frame/photo_select/config".into(),json!({
        "name":"Photo Select","unique_id":"photo_frame_select","command_topic":"frame/photo/set",
        "state_topic":"frame/state","value_template":"{{ value_json.current_photo }}","options":all,
        "device":{"identifiers":["photo_frame"],"name":device_name,"model":"Photo Frame Server","manufacturer":"Custom"}
    }).to_string());
    let mut playlists = vec![SELECT.into(), CLEAR.into()];
    for row in tx
        .prepare("SELECT name || ' [' || id || ']' FROM playlist ORDER BY id")?
        .query_map([], |r| r.get(0))?
    {
        playlists.push(row?);
    }
    for frame in server::frame_list(&tx)? {
        let Some(id) = frame["id"].as_str() else {
            continue;
        };
        if id.is_empty() || id.contains(['/', '+', '#', '\0']) {
            continue;
        }
        let photos = tx
            .prepare_cached(
                r#"SELECT p.filename FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id
            WHERE e.playlist_id=? ORDER BY e."order",e.id"#,
            )?
            .query_map([frame["playlist_id"].as_i64()], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (title, next_up): (Option<String>, Option<String>) = tx.query_row(
            "SELECT p.heading, coalesce(n.filename,p.filename) FROM photo_frame f
            LEFT JOIN pfa_stills p ON p.id=f.current_photo_id
            LEFT JOIN pfa_settings s ON s.frame_id=f.id
            LEFT JOIN playlist_entry e ON e.id=s.pending AND e.playlist_id=f.playlist_id
            LEFT JOIN pfa_stills n ON n.id=e.photo_id WHERE f.id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let sleep = frame["sleep_interval"].as_f64().unwrap_or(5.).to_string();
        let shuffle = frame["shuffle_enabled"] == true;
        let deep = frame["deep_sleep_enabled"] == true;
        let status = frame["status"][0].as_i64().unwrap_or(0);
        let iso = |key: &str| frame[key].as_str().map(|s| s.replace(' ', "T"));
        entities(&mut out, &frame, id, &playlists, &photos, &sleep);
        let mut state = |key: &str, value: String| {
            out.insert(format!("frame/{id}/{key}"), value);
        };
        state("playlist_state", SELECT.into());
        state("state",json!({"state":if status==2{"playing"}else{"paused"},
            "shuffle_enabled":shuffle.to_string(),"deep_sleep_enabled":deep.to_string(),
            "sleep_interval":sleep,"last_wake_time":iso("last_wake_time"),"next_wake_time":iso("next_wake_time"),
            "next_up":next_up}).to_string());
        state(
            "attributes",
            json!({"media_title":title,"media_artist":"Photo Frame","source":"playlist",
            "shuffle":shuffle,"playlist_position":photos.len(),"playlist_length":photos.len(),
            "last_updated":chrono::Utc::now().naive_utc().to_string().replace(' ',"T")})
            .to_string(),
        );
        state(
            "power/state",
            if matches!(status, 1 | 2) { "ON" } else { "OFF" }.into(),
        );
        state("sleep_interval/state", sleep);
        state("deep_sleep/state", deep.to_string());
        state("shuffle/state", shuffle.to_string());
    }
    tx.commit()?;
    Ok(out)
}

fn client(s: &Settings) -> (AsyncClient, EventLoop) {
    let mut options = MqttOptions::new(
        format!("pfa-{}", uuid::Uuid::new_v4().simple()),
        &s.broker,
        s.port,
    );
    options
        .set_keep_alive(Duration::from_secs(60))
        .set_max_packet_size(64 * 1024, 16 * 1024 * 1024);
    if !s.username.is_empty() {
        options.set_credentials(&s.username, &s.password);
    }
    AsyncClient::new(options, 32)
}

pub(super) fn probe(s: Settings) -> bool {
    // api() is synchronous, including when invoked from an async host.
    // Never nest a Tokio runtime in the caller's thread.
    thread::Builder::new()
        .name("pfa-mqtt-probe".into())
        .spawn(move || test_connection(&s))
        .is_ok_and(|t| t.join().unwrap_or(false))
}

fn test_connection(s: &Settings) -> bool {
    // Use a separate client without any subscriptions or retained messages.
    let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    let success = runtime.block_on(async {
        let (_client, mut events) = client(s);
        matches!(
            time::timeout(Duration::from_secs(5), events.poll()).await,
            Ok(Ok(Event::Incoming(Packet::ConnAck(_))))
        )
    });
    runtime.shutdown_background();
    success
}

type Status = Arc<Mutex<&'static str>>;

pub(super) struct Broker {
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
    status: Status,
}

impl Broker {
    pub(super) fn start(db: PathBuf, s: Settings) -> Result<Self, String> {
        let (stop, rx) = oneshot::channel();
        let status = Arc::new(Mutex::new("Connecting..."));
        let shared = status.clone();
        let worker = thread::Builder::new()
            .name("pfa-mqtt".into())
            .spawn(move || {
                let Ok(rt) = Builder::new_current_thread().enable_all().build() else {
                    return;
                };
                rt.block_on(async {
                    tokio::select! {
                        _=rx=>(),
                        _=run(db,s,shared)=>(),
                    }
                });
                rt.shutdown_background();
            })
            .map_err(|_| "Cannot start MQTT worker")?;
        Ok(Self {
            stop: Some(stop),
            worker: Some(worker),
            status,
        })
    }
    pub(super) fn status(&self) -> &'static str {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            return "Disconnected";
        }
        *self.status.lock().unwrap()
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn run(path: PathBuf, s: Settings, status: Status) {
    let mut backoff = 1;
    let mut previous = Snapshot::new();
    loop {
        *status.lock().unwrap() = "Connecting...";
        if let Ok(db) = playback::open_trial(&path) {
            let (client, mut events) = client(&s);
            if matches!(events.poll().await, Ok(Event::Incoming(Packet::ConnAck(_)))) {
                *status.lock().unwrap() = "Connected";
                let started = Instant::now();
                // Drive rumqttc while publishing. A full request queue must
                // never block the event loop that drains it.
                let (tx, rx) = mpsc::channel(32);
                tokio::select! {
                    _=receive(&mut events,tx)=>(),
                    _=synchronize(&db,&s.device_name,client,rx,&mut previous)=>(),
                }
                if started.elapsed() >= Duration::from_secs(30) {
                    backoff = 1;
                }
            }
        }
        *status.lock().unwrap() = "Disconnected";
        time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}
async fn receive(events: &mut EventLoop, tx: mpsc::Sender<Publish>) {
    while let Ok(event) = events.poll().await {
        if let Event::Incoming(Packet::Publish(msg)) = event
            && !msg.retain
            && tx.try_send(msg).is_err()
        {
            return;
        }
    }
}

async fn synchronize(
    db: &Connection,
    name: &str,
    client: AsyncClient,
    mut rx: mpsc::Receiver<Publish>,
    previous: &mut Snapshot,
) -> Result<(), Box<dyn std::error::Error>> {
    for filter in SUBSCRIPTIONS {
        client.subscribe(filter, QoS::AtMostOnce).await?;
    }
    let mut timer = time::interval(Duration::from_secs(2));
    let mut last_version = None;
    let mut updated = Instant::now();
    loop {
        let mut force = false;
        let mut notification = None;
        tokio::select! {
            Some(msg)=rx.recv()=>{
                let Ok(text)=std::str::from_utf8(&msg.payload) else{continue;};
                let Ok(note)=dispatch(db,&msg.topic,text) else{continue;};
                notification=note;
                force=true;
            }
            _=timer.tick()=>()
        }
        let version = playback::data_version(db)?;
        if !force && Some(version) == last_version && updated.elapsed() < Duration::from_secs(60) {
            continue;
        }
        let current = snapshot(db, name)?;
        publish_snapshot(
            &client,
            previous,
            &current,
            last_version.is_none(),
            notification,
        )
        .await?;
        *previous = current;
        last_version = Some(version);
        updated = Instant::now();
    }
}

pub(super) async fn publish_snapshot(
    client: &AsyncClient,
    previous: &Snapshot,
    current: &Snapshot,
    refresh: bool,
    notification: Option<Notification>,
) -> Result<(), rumqttc::ClientError> {
    for key in previous.keys().filter(|k| !current.contains_key(*k)) {
        client.publish(key, QoS::AtMostOnce, true, "").await?;
    }
    for (key, value) in current {
        if refresh
            || previous.get(key) != Some(value)
            || (notification.is_some() && key.ends_with("/playlist_state"))
        {
            client
                .publish(key, QoS::AtMostOnce, true, value.as_bytes())
                .await?;
        }
    }
    if let Some((topic, value)) = notification {
        client.publish(topic, QoS::AtMostOnce, false, value).await?;
    }

    Ok(())
}
