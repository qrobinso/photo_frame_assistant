//! Loopback HTTP adapter for isolated device trials. A single bounded worker
//! owns SQLite and the byte cache. Socket writes run independently in Axum.
mod cache;
mod devices;
mod disk;
mod profiles;
mod web;
use crate::{
    render::{Panel, RenderError},
    store::playback::{self, Frame},
};
use axum::extract::Path as RoutePath;
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{Method, StatusCode},
    response::Response,
    routing::{get, post},
};
use cache::{Cache, Format};
use rusqlite::Connection;
use serde::Deserialize;
use sha2::Digest;
use std::{
    error::Error,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Error)]
enum DeliveryError {
    #[error("media source is unavailable")]
    Source,

    #[error("delivery expired or state changed")]
    Retry,
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Http(#[from] axum::http::Error),
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    device_id: String,
    #[serde(rename = "type", default)]
    kind: String,
}

fn epaper(capabilities: Option<&str>) -> bool {
    let Some(mut value) =
        capabilities.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return false;
    };
    if let Some(raw) = value.as_str() {
        value = serde_json::from_str(raw).unwrap_or_default();
    }
    let display = ["display_type", "screen_type"]
        .iter()
        .find_map(|key| value.get(*key)?.as_str().filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    display.contains("e-paper") || display.contains("epaper")
}

fn format(frame: &Frame, kind: &str) -> Format {
    match kind {
        "compressed" => Format::Packed(Panel::Waveshare, frame.landscape),
        "epd" | "epaper" => Format::Packed(Panel::Seeed, frame.landscape),
        "rgb565" if epaper(frame.capabilities.as_deref()) => {
            Format::Packed(Panel::Seeed, frame.landscape)
        }
        "rgb565" => {
            let (w, h) = frame
                .resolution
                .as_deref()
                .and_then(|s| s.split_once(['x', 'X']))
                .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
                .filter(|&(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 4_000_000)
                .unwrap_or((320, 240));
            Format::Lcd(w, h)
        }
        _ => Format::Jpeg,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

struct Worker {
    db: Connection,
    uploads: PathBuf,
    cache: Cache,
}

enum Operation {
    Profile(String, &'static str, serde_json::Value),
    Image(Request),
    Warm(Request),
    Settings(String),
    Register(serde_json::Value),
    Diagnostic(serde_json::Value),
    Time,
}
struct Job {
    operation: Operation,
    deadline: Instant,
    reply: oneshot::Sender<Result<Response, DeliveryError>>,
}

impl Job {
    fn check(&self) -> Result<(), DeliveryError> {
        if self.reply.is_closed() || Instant::now() >= self.deadline {
            return Err(DeliveryError::Retry);
        }
        Ok(())
    }
}

impl Worker {
    fn deliver(&mut self, job: &Job) -> Result<Response, DeliveryError> {
        job.check()?;
        let request = match &job.operation {
            Operation::Profile(id, action, data) => return self.profile(id, action, data),
            Operation::Register(data) => return devices::register(&mut self.db, data),
            Operation::Diagnostic(data) => return devices::diagnostic(&self.db, data),
            Operation::Settings(id) => return devices::settings(&mut self.db, id),
            Operation::Time => {
                let zone = web::system::timezone();
                let local = chrono::Utc::now().with_timezone(&zone);
                let utc: String =
                    self.db
                        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%f','now')", [], |r| {
                            r.get(0)
                        })?;
                return Ok(axum::response::IntoResponse::into_response(Json(
                    serde_json::json!({
                        "utc_time":utc,"local_time":local.naive_local().to_string(),"timezone":[zone.name(),zone.name()],"utc_offset":web::system::offset()
                    }),
                )));
            }
            Operation::Image(request) | Operation::Warm(request) => request,
        };
        let id = &request.device_id;
        playback::forgive_changed(&self.db, &self.uploads)?;
        let version = playback::data_version(&self.db)?;
        let frame = playback::frame(&self.db, id)?;
        let format = format(&frame, &request.kind);
        let mut recipe = profiles::Recipe::load(&self.db, id)?;
        if !recipe.matches(format) {
            recipe.settings.palette = None;
        }
        let warm = matches!(job.operation, Operation::Warm(_));
        let selected = frame.select(&self.db, if warm { i64::MAX } else { now_ms() })?;
        if warm && selected.is_none() {
            return Ok(Response::new(Body::empty()));
        }
        // Keep the picture on the wall when every photo is unreadable, for
        // example while the library volume is offline.
        if selected.is_none() && frame.has_photos(&self.db)? {
            return Err(DeliveryError::Source);
        }
        let source = selected.as_ref().map(|s| {
            if s.variant
                .as_ref()
                .is_none_or(|v| !self.uploads.join(v).is_file())
                || (recipe.settings.palette.is_some()
                    && !s
                        .variant
                        .as_ref()
                        .is_some_and(|v| v.ends_with("_p.jpg") || v.ends_with("_l.jpg")))
            {
                return s.filename.as_str();
            }
            s.variant
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.filename)
        });
        let rendered = self
            .cache
            .get(&self.uploads, source, format, &recipe.settings);
        if rendered.is_err()
            && let Some(s) = &selected
            && let Some(file) = source
            && playback::failed(&self.db, &self.uploads, s.photo, file)?
        {
            web::system::log("ERROR", &format!("Skipping unreadable photo {}", s.photo));
        }
        let (body, hit) = rendered?;
        if warm {
            return Ok(Response::new(Body::empty()));
        }
        let photo_id = if let Format::Packed(panel, _) = format
            && recipe.tokens()
            && matches!(request.kind.as_str(), "compressed" | "epaper" | "epd")
            && selected.is_some()
        {
            crate::render::token(panel, sha2::Sha256::digest(&body).into(), recipe.counter)
        } else {
            selected.as_ref().map_or(0, |s| s.photo).to_string()
        };
        let name = selected
            .as_ref()
            .map_or("welcome.jpg", |s| s.filename.as_str());
        let safe_name: String = name
            .chars()
            .take(240)
            .map(|c| {
                if c.is_ascii_graphic() && !matches!(c, '/' | '\\') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let response = Response::builder()
            .header("Content-Length", body.len())
            .header(
                "Content-Type",
                if format == Format::Jpeg {
                    "image/jpeg"
                } else {
                    "application/octet-stream"
                },
            )
            .header("X-Photo-ID", photo_id)
            .header("X-Photo-Filename", safe_name)
            .header("X-PFA-Cache", if hit { "hit" } else { "miss" })
            .header("Cache-Control", "no-cache, no-store, must-revalidate")
            .header("Pragma", "no-cache")
            .header("Expires", "0")
            .body(Body::from(body))?;
        job.check()?;
        if let (Some(playlist), Some(selection)) = (frame.playlist, selected)
            && !playback::offer(&mut self.db, version, id, playlist, &selection, now_ms())?
        {
            return Err(DeliveryError::Retry);
        }
        if !frame.id.is_empty()
            && matches!(
                request.kind.as_str(),
                "epaper" | "epd" | "compressed" | "rgb565"
            )
        {
            let _=self.db.execute("INSERT INTO pfa_format(frame_id,kind) VALUES(?,?) ON CONFLICT(frame_id) DO UPDATE SET kind=excluded.kind WHERE kind!=excluded.kind",rusqlite::params![id,request.kind]);
        }
        Ok(response)
    }
}

async fn next_photo(
    method: Method,
    State(queue): State<mpsc::Sender<Job>>,
    Query(request): Query<Request>,
) -> Result<Response, StatusCode> {
    // Axum automatically routes HEAD through GET. It must never consume an entry.
    if method != Method::GET {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if request.device_id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    submit(queue, Operation::Image(request)).await
}

async fn submit(queue: mpsc::Sender<Job>, operation: Operation) -> Result<Response, StatusCode> {
    const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
    let (reply, pending) = oneshot::channel();
    let deadline = Instant::now() + Duration::from_secs(8);
    queue
        .try_send(Job {
            operation,
            deadline,
            reply,
        })
        .map_err(|_| BUSY)?;
    tokio::time::timeout_at(deadline.into(), pending)
        .await
        .map_err(|_| BUSY)?
        .map_err(|_| BUSY)?
        .map_err(|err| {
            eprintln!("Photo delivery failed: {err}");
            BUSY
        })
}

pub fn serve(
    path: &Path,
    uploads: &Path,
    port: u16,
    listen: std::net::IpAddr,
    config: Option<&Path>,
    online: bool,
) -> Result<(), Box<dyn Error>> {
    let db = playback::open_trial(path)?;
    let listener = std::net::TcpListener::bind((listen, port))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let uploads = uploads.canonicalize()?;
    if !uploads.is_dir() {
        return Err("expected an uploads directory".into());
    }
    let worker_uploads = uploads.clone();
    let mut worker = Worker {
        db,
        uploads,
        cache: Cache::new(path),
    };
    let (queue, mut rx) = mpsc::channel::<Job>(32);
    std::thread::Builder::new()
        .name("pfa-delivery".into())
        .spawn(move || {
            while let Some(job) = rx.blocking_recv() {
                let result = worker.deliver(&job);
                let _ = job.reply.send(result);
            }
        })?;
    let config = config
        .map(PathBuf::from)
        .unwrap_or_else(|| path.with_extension("pfa"));
    std::fs::create_dir_all(&config)?;
    web::system::init(&config, port)?;
    let admin = web::start(path, &worker_uploads, &config, online)?;
    crate::lan::start(path, &config, port, online)?;
    if online {
        background(path, queue.clone())?;
    }
    let app = Router::new()
        .route("/health/live", get(|| async { "ok" }))
        .route(
            "/health/ready",
            get({
                let queue = queue.clone();
                move || async move {
                    if queue.is_closed() {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    }
                }
            }),
        )
        .route(
            "/api/register_frame",
            post(|State(q), Json(data)| submit(q, Operation::Register(data))),
        )
        .route(
            "/api/diagnostic",
            post(|State(q), Json(data)| submit(q, Operation::Diagnostic(data))),
        )
        .route(
            "/api/settings",
            get(
                |method: Method, State(q), Query(req): Query<Request>| async move {
                    if method != Method::GET {
                        return Err(StatusCode::METHOD_NOT_ALLOWED);
                    }
                    submit(q, Operation::Settings(req.device_id)).await
                },
            ),
        )
        .route(
            "/api/server-time",
            get(|State(q)| submit(q, Operation::Time)),
        )
        .route(
            "/api/current_photo",
            get(|method, queue, Query(mut request): Query<Request>| {
                request.kind.clear();
                next_photo(method, queue, Query(request))
            }),
        )
        .route(
            "/api/frames/{id}/render-preview",
            post(|State(q), RoutePath(id), Json(data)| {
                submit(q, Operation::Profile(id, "preview", data))
            }),
        )
        .route(
            "/api/frames/{id}/render-settings",
            get(|State(q), RoutePath(id)| {
                submit(q, Operation::Profile(id, "read", serde_json::Value::Null))
            })
            .put(|State(q), RoutePath(id), Json(data)| {
                submit(q, Operation::Profile(id, "save", data))
            }),
        )
        .route(
            "/api/frames/{id}/resend",
            post(|State(q), RoutePath(id)| {
                submit(q, Operation::Profile(id, "resend", serde_json::Value::Null))
            }),
        )
        .route("/api/next_photo", get(next_photo))
        .nest_service(
            "/static/images",
            tower_http::services::ServeDir::new("static/images"),
        )
        .nest_service(
            "/static/fonts",
            tower_http::services::ServeDir::new("static/fonts"),
        )
        .fallback(web::dispatch)
        .layer(axum::extract::DefaultBodyLimit::max(web::MAX_BODY))
        .layer(axum::Extension(admin))
        .with_state(queue);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener)?;
            println!("http://{}", listener.local_addr()?);
            let result = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown())
                .await;
            crate::lan::shutdown();
            result
        })?;
    Ok(())
}

pub fn command(
    db: &Connection,
    frame: &str,
    action: &str,
    data: &serde_json::Value,
) -> Result<(), String> {
    web::command(db, frame, action, data)
}
pub fn frame_list(db: &Connection) -> Result<Vec<serde_json::Value>, String> {
    web::frame_list(db)
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// One timer owner. Speculative work only enters an idle device queue, one
/// recipe at a time. It never commits a playback offer.
fn background(path: &Path, queue: mpsc::Sender<Job>) -> Result<(), Box<dyn Error>> {
    let db = playback::open_trial(path)?;
    std::thread::Builder::new()
        .name("pfa-timers".into())
        .spawn(move || {
            let mut previous = -1;
            let mut pending = std::collections::VecDeque::new();
            while !queue.is_closed() {
                if let Ok(frames) = frame_list(&db) {
                    for f in frames {
                        if f["type"] == "virtual"
                            && f["deep_sleep_status"] != true
                            && f["next_ms"].as_i64().unwrap_or(0) <= now_ms()
                            && let Some(id) = f["id"].as_str()
                        {
                            let _ = command(&db, id, "next", &serde_json::Value::Null);
                        }
                    }
                }
                if let Ok(version) = playback::data_version(&db)
                    && version != previous
                {
                    previous = version;
                    if let Ok(mut query) = db.prepare(
                        "SELECT frame_id,kind FROM pfa_format ORDER BY frame_id LIMIT 1024",
                    ) && let Ok(rows) = query.query_map([], |r| {
                        Ok(Request {
                            device_id: r.get(0)?,
                            kind: r.get(1)?,
                        })
                    }) {
                        for r in rows.flatten() {
                            if !pending.iter().any(|p: &Request| p.device_id == r.device_id) {
                                pending.push_back(r);
                            }
                        }
                    }
                }
                if queue.capacity() == queue.max_capacity()
                    && let Some(r) = pending.pop_front()
                {
                    let (reply, rx) = oneshot::channel();
                    if queue
                        .try_send(Job {
                            operation: Operation::Warm(r),
                            deadline: Instant::now() + Duration::from_secs(8),
                            reply,
                        })
                        .is_ok()
                    {
                        let _ = rx.blocking_recv();
                    }
                }
                std::thread::sleep(Duration::from_millis(if pending.is_empty() {
                    1000
                } else {
                    150
                }));
            }
        })?;
    Ok(())
}

/// Preview the next three scheduler instants. A finite horizon also bounds
/// work on impossible dates such as February 31.
pub fn next_runs(cron: &str, zone: chrono_tz::Tz) -> Option<Vec<String>> {
    let schedule = web::schedule::Schedule::parse(cron)?;
    let start = chrono::Utc::now().timestamp() / 60;
    Some(
        (1..=366 * 24 * 60 * 4)
            .filter_map(|m| chrono::DateTime::from_timestamp((start + m) * 60, 0))
            .filter(|t| schedule.matches(*t, zone))
            .take(3)
            .map(|d| d.with_timezone(&zone).to_rfc3339())
            .collect(),
    )
}
