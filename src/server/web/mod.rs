//! Management requests have their own bounded queue and SQLite connection.
mod albums;
mod frames;
mod host;
mod library;
mod pages;
pub(super) mod schedule;
pub(super) mod system;
use super::{Cache, DeliveryError, Worker, playback};
use axum::{
    Extension, Json,
    extract::{FromRequest, Multipart, Request},
    http::{Method, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use rusqlite::{Connection, Params, params, types::ValueRef};
use serde_json::{Value, json};
use std::{error::Error, path::Path};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("Rate limited")]
    Limited(u64),
    #[error("{1}")]
    Input(u16, &'static str),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Delivery(#[from] DeliveryError),
    #[error(transparent)]
    Template(#[from] minijinja::Error),
    #[error(transparent)]
    Image(#[from] image::ImageError),
}
const MISSING: Failure = Failure::Input(404, "Not found");
const INVALID: Failure = Failure::Input(400, "Invalid input");
const CONFLICT: Failure = Failure::Input(409, "Conflict");
type Result<T> = std::result::Result<T, Failure>;
fn failure(code: u16, msg: &str) -> Response {
    (
        StatusCode::from_u16(code).unwrap(),
        Json(json!({"success":false,"error":msg})),
    )
        .into_response()
}
fn ok(v: Value) -> Response {
    Json(v).into_response()
}
fn success() -> Response {
    ok(json!({"success":true}))
}
fn id(v: &Value) -> Result<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|&n| n > 0)
        .ok_or(INVALID)
}
fn name(v: &Value) -> Result<&str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(INVALID)
}
fn rows(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut s = db.prepare_cached(sql)?;
    let names: Vec<String> = s.column_names().map(String::from).collect();
    let data = s
        .query_map(args, |r| {
            let mut row = json!({});
            for (i, k) in names.iter().enumerate() {
                row[k] = match r.get_ref(i)? {
                    ValueRef::Integer(n)
                        if k.ends_with("_enabled")
                            || matches!(
                                k.as_str(),
                                "enabled" | "success" | "last_run_ok" | "snap_to_hour"
                            ) =>
                    {
                        json!(n != 0)
                    }
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(n) => json!(n),
                    ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                    _ => Value::Null,
                };
            }
            Ok(row)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(data)
}
fn one(db: &Connection, sql: &str, args: impl Params) -> Result<Value> {
    rows(db, sql, args)?.pop().ok_or(MISSING)
}
pub(super) struct Task {
    path: String,
    method: Method,
    data: Value,
    file: Option<Vec<u8>>,
    reply: oneshot::Sender<Response>,
}
/// A full-size upload after base64, with room for the JSON around it.
pub(super) const MAX_BODY: usize = crate::render::MAX_BYTES / 3 * 4 + 1024 * 1024;
type Queue = mpsc::Sender<Task>;
pub(super) fn start(
    path: &Path,
    uploads: &Path,
    config: &Path,
    online: bool,
) -> std::result::Result<Queue, Box<dyn Error>> {
    let mut worker = Worker {
        db: playback::open_trial(path)?,
        uploads: uploads.into(),
        cache: Cache::new(path),
    };
    let host = host::Host::start(path, uploads, config, online)?;
    let (tx, mut rx) = mpsc::channel::<Task>(8);
    std::thread::Builder::new()
        .name("pfa-management".into())
        .spawn(move || {
            while let Some(task) = rx.blocking_recv() {
                if task.reply.is_closed() {
                    continue;
                }
                let response = match handle(&mut worker, &task, &host) {
                    Ok(r) => r,
                    Err(Failure::Input(code, msg)) => failure(code, msg),
                    Err(Failure::Sql(e))
                        if e.sqlite_error_code()
                            == Some(rusqlite::ErrorCode::ConstraintViolation) =>
                    {
                        failure(409, "Already exists or still in use")
                    }
                    Err(e) => {
                        system::log("ERROR", "Management request failed");
                        eprintln!("Management error: {e}");
                        failure(500, "Request failed")
                    }
                };
                let _ = task.reply.send(response);
            }
        })?;
    Ok(tx)
}
pub(super) async fn dispatch(
    Extension(tx): Extension<Queue>,
    req: Request,
) -> std::result::Result<Response, StatusCode> {
    let method = req.method().clone();
    let path = percent_encoding::percent_decode_str(req.uri().path())
        .decode_utf8()
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .into_owned();
    let mut data: Value = serde_urlencoded::from_str(req.uri().query().unwrap_or_default())
        .unwrap_or_else(|_| json!({}));
    let mut file = None;
    let bad = |_| StatusCode::BAD_REQUEST;
    let content = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if content.starts_with("multipart/form-data") {
        let mut form = Multipart::from_request(req, &()).await.map_err(bad)?;
        while let Some(part) = form.next_field().await.map_err(|e| e.status())? {
            let key = part.name().unwrap_or("").to_owned();
            if key == "photo" {
                if part.file_name().is_some_and(|n| {
                    matches!(
                        n.to_lowercase().rsplit('.').next(),
                        Some("mp4" | "mov" | "webm" | "avi")
                    )
                }) {
                    return Ok(failure(415, "Still images only"));
                }
                file = Some(part.bytes().await.map_err(|e| e.status())?.to_vec());
            } else {
                data[key] = json!(part.text().await.map_err(|e| e.status())?);
            }
        }
    } else if content.starts_with("application/json")
        || content.starts_with("application/x-www-form-urlencoded")
    {
        let json_body = content.starts_with("application/json");
        let b = axum::body::to_bytes(req.into_body(), MAX_BODY)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        if !b.is_empty() {
            data = if json_body {
                serde_json::from_slice(&b).map_err(|_| StatusCode::BAD_REQUEST)?
            } else {
                serde_urlencoded::from_bytes(&b).map_err(|_| StatusCode::BAD_REQUEST)?
            };
        }
    }
    if !data.is_object() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (reply, rx) = oneshot::channel();
    tx.try_send(Task {
        path,
        method,
        data,
        file,
        reply,
    })
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    rx.await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
fn handle(w: &mut Worker, t: &Task, host: &host::Host) -> Result<Response> {
    let parts: Vec<_> = t.path.trim_matches('/').split('/').collect();
    let p = parts.as_slice();
    let method = t.method.as_str();
    let d = &t.data;
    match (method, p) {
        ("GET", [""]) => Ok(Redirect::to("/manage_frames").into_response()),
        (_, ["api", "network", ..] | ["api", "plugins", "install-playwright", ..]) => {
            Err(Failure::Input(410, "Removed in PFA 2.0"))
        }
        ("GET", ["api", "plugins", "playwright-status"]) => Ok(ok(
            json!({"installed":true,"required":false,"runtime":"rust"}),
        )),
        (_, ["api", "server", ..]) => system::api(method, &p[2..], d),
        (
            _,
            ["api", "discovery", ..]
            | ["api", "discovered_frames" | "restart_discovery"]
            | ["api", "integrations", "mqtt", ..],
        ) => {
            let (code, v) = crate::lan::api(method, &t.path, d);
            Ok((StatusCode::from_u16(code).unwrap(), Json(v)).into_response())
        }
        (_, ["api", "plugins", ..]) => host.api(w, method, &p[2..], d),
        (_, ["api", "custom-playlists", ..]) => albums::handle(&w.db, method, &p[2..], d),
        (
            "GET",
            ["upload" | "manage_frames" | "integrations" | "plugins" | "info" | "playlists"]
            | ["frame", _]
            | ["playlists", _, "edit"]
            | ["frames", _, "settings" | "playlist"],
        ) => pages::show(&w.db, &w.uploads, p, d),
        (_, ["api", "photos" | "gallery" | "playlist", ..] | ["photos", ..] | ["upload"]) => {
            library::handle(w, method, p, d, t.file.as_deref())
        }
        (_, ["api", "frames" | "frame", ..] | ["frames", ..] | ["manage_frames"]) => {
            frames::handle(w, method, p, d)
        }
        _ => Err(MISSING),
    }
}
pub(super) fn command(
    db: &Connection,
    frame: &str,
    action: &str,
    data: &Value,
) -> std::result::Result<(), String> {
    frames::command(db, frame, action, data).map_err(|e| e.to_string())
}
pub(super) fn frame_list(db: &Connection) -> std::result::Result<Vec<Value>, String> {
    frames::list(db).map_err(|e| e.to_string())
}
