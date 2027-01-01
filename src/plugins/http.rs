//! Blocking provider transport. Never propagate a request URL, response body,
//! or reqwest error into the run history. Some providers require query keys.
use reqwest::blocking::{Client, Request, RequestBuilder};
use serde_json::Value;
use std::{io::Read, sync::LazyLock, time::Duration};

pub(super) static CLIENT: LazyLock<Result<Client, String>> = LazyLock::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(2)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent("PhotoFrameAssistant/2.0")
        .build()
        .map_err(|_| "Could not initialize the plugin HTTP client".into())
});

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("Provider returned HTTP {0}")]
    Status(u16),
    #[error("Provider rate limited requests. Retry after {0} seconds")]
    RateLimited(u64),
    #[error("Provider request failed")]
    Request,
    #[error("Provider response exceeds size limit")]
    Size,
}
pub(super) type Transport<'a> = dyn Fn(Request, usize) -> Result<Vec<u8>, Error> + 'a;

pub(super) fn send(request: Request, limit: usize) -> Result<Vec<u8>, Error> {
    let response = CLIENT
        .as_ref()
        .map_err(|_| Error::Request)?
        .execute(request)
        .map_err(|_| Error::Request)?;
    if response.status().as_u16() == 429 {
        let delay = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        return Err(Error::RateLimited(delay));
    }
    if !response.status().is_success() {
        return Err(Error::Status(response.status().as_u16()));
    }
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(Error::Size);
    }
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Request)?;
    if bytes.len() > limit {
        return Err(Error::Size);
    }
    Ok(bytes)
}

pub(super) struct Http<'a> {
    pub client: &'a Client,
    pub send: &'a Transport<'a>,
}

impl Http<'_> {
    fn fetch(&self, request: RequestBuilder, limit: usize) -> Result<Vec<u8>, Error> {
        (self.send)(request.build().map_err(|_| Error::Request)?, limit)
    }
    pub fn json(&self, request: RequestBuilder) -> Result<Value, String> {
        let bytes = self
            .fetch(
                request.header("Accept", "application/json"),
                8 * 1024 * 1024,
            )
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|_| "Invalid JSON from provider".into())
    }
    pub fn photo(&self, request: RequestBuilder) -> Result<Vec<u8>, Error> {
        self.fetch(
            request.timeout(Duration::from_secs(45)),
            crate::render::MAX_BYTES,
        )
    }
    pub fn track(&self, request: RequestBuilder) {
        // Exactly one best-effort notification. No automatic retries or redirects.
        let _ = self.fetch(request.timeout(Duration::from_secs(10)), 64 * 1024);
    }
}
