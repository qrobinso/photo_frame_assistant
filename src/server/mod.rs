//! Loopback HTTP adapter for isolated device trials. A single bounded worker
//! owns SQLite and the byte cache. Socket writes run independently in Axum.
mod cache;
mod devices;
use crate::{
    render::{Panel, RenderError},
    store::playback::{self, Frame},
};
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
    #[error("shuffle is not available in this trial")]
    Shuffle,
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
    Image(Request),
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
            Operation::Register(data) => return devices::register(&mut self.db, data),
            Operation::Diagnostic(data) => return devices::diagnostic(&self.db, data),
            Operation::Settings(id) => return devices::settings(&mut self.db, id),
            Operation::Time => {
                let utc: String =
                    self.db
                        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%f','now')", [], |r| {
                            r.get(0)
                        })?;
                return Ok(axum::response::IntoResponse::into_response(Json(
                    serde_json::json!({
                        "utc_time":utc,"local_time":utc,"timezone":["UTC","UTC"],"utc_offset":0.0
                    }),
                )));
            }
            Operation::Image(request) => request,
        };
        let id = &request.device_id;
        let version = playback::data_version(&self.db)?;
        let frame = playback::frame(&self.db, id)?;
        if frame.shuffle {
            return Err(DeliveryError::Shuffle);
        }
        let format = format(&frame, &request.kind);
        let selected = frame.select(&self.db, now_ms())?;
        let source = selected.as_ref().map(|s| {
            s.variant
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.filename)
        });
        let (body, hit) = self.cache.get(&self.uploads, source, format)?;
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
            .header(
                "X-Photo-ID",
                selected.as_ref().map_or(0, |s| s.photo).to_string(),
            )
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
            if matches!(err, DeliveryError::Shuffle) {
                StatusCode::NOT_IMPLEMENTED
            } else {
                BUSY
            }
        })
}

pub fn serve(path: &Path, uploads: &Path, port: u16) -> Result<(), Box<dyn Error>> {
    let db = playback::open_trial(path)?;
    let uploads = uploads.canonicalize()?;
    if !uploads.is_dir() {
        return Err("expected an uploads directory".into());
    }
    let mut worker = Worker {
        db,
        uploads,
        cache: Cache::default(),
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
        .route("/api/next_photo", get(next_photo))
        .with_state(queue);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
            println!("http://{}", listener.local_addr()?);
            axum::serve(listener, app).await
        })?;
    Ok(())
}
