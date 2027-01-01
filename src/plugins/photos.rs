use super::{Content, Run, Snapshot, http::Error, text};
use chrono::{Datelike, Local};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
pub(super) enum Photo {
    FrontPage,
    Unsplash {
        photographer: String,
    },
    Nasa {
        title: String,
        explanation: String,
        credit: String,
    },
}
fn photo(run: &Run, kind: Photo, asset: Vec<u8>) -> Snapshot {
    let mut result = run.freeze(Content::Photo(kind));
    result.asset = asset;
    result
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
pub(super) fn front_pages(run: &Run) -> Result<Snapshot, String> {
    let mut code = run.field("custom_code").to_uppercase();
    if code.is_empty() {
        code = run.field("newspaper").into();
    }
    if !valid_id(&code) {
        return Err("Invalid newspaper code".into());
    }
    let today = run.now.with_timezone(&Local).date_naive();
    for date in [today, today.pred_opt().ok_or("Invalid date")?] {
        let url = format!(
            "https://cdn.freedomforum.org/dfp/jpg{}/lg/{code}.jpg",
            date.day()
        );
        let req = run
            .http
            .client
            .get(url)
            .header("Referer", "https://frontpages.freedomforum.org/");
        match run.http.photo(req) {
            Ok(asset) => return Ok(photo(run, Photo::FrontPage, asset)),
            Err(Error::Status(404)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("No front page found for today or yesterday".into())
}

fn remote(value: &Value) -> Result<Url, String> {
    let url = Url::parse(text(value)).map_err(|_| "Missing provider image URL")?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("Invalid provider image URL".into());
    }
    Ok(url)
}

pub(super) fn nasa_apod(run: &Run) -> Result<Snapshot, String> {
    let req = run
        .http
        .client
        .get("https://api.nasa.gov/planetary/apod")
        .query(&[("api_key", run.field("api_key")), ("hd", "True")]);
    let data = run.http.json(req)?;
    if data["media_type"] == "video" {
        return Err("Skipped today's APOD video".into());
    }
    let download = |url| run.http.photo(run.http.client.get(url));
    let asset = match remote(&data["hdurl"]).ok().map(download) {
        Some(Ok(bytes)) if crate::render::decode(&bytes).is_ok() => bytes,
        Some(Err(e @ Error::RateLimited(_))) => return Err(e.to_string()),
        _ => download(remote(&data["url"])?).map_err(|e| e.to_string())?,
    };
    let mut credit = text(&data["date"]).to_owned();
    let owner = text(&data["copyright"]);
    if !owner.is_empty() {
        credit.push_str(&format!("   ·   © {owner}"));
    }
    let explanation = if run.field("show_explanation") == "yes" {
        text(&data["explanation"])
    } else {
        ""
    };
    Ok(photo(
        run,
        Photo::Nasa {
            title: text(&data["title"]).into(),
            explanation: explanation.into(),
            credit,
        },
        asset,
    ))
}

pub(super) fn unsplash(run: &Run) -> Result<Snapshot, String> {
    let authorization = format!("Client-ID {}", run.field("api_key"));
    let mut req = run
        .http
        .client
        .get("https://api.unsplash.com/photos/random")
        .header("Authorization", &authorization)
        .header("Accept-Version", "v1")
        .query(&[
            ("query", run.field("query")),
            ("count", "1"),
            ("content_filter", "high"),
        ]);
    let orientation = run.field("orientation");
    if orientation != "any" {
        req = req.query(&[("orientation", orientation)]);
    }
    let data = run.http.json(req)?;
    let selected = if data.is_array() { &data[0] } else { &data };
    let url = remote(&selected["urls"]["full"])?;
    // Never forward Client-ID to a host supplied by the upstream response.
    if let Ok(track) = remote(&selected["links"]["download_location"])
        && track.host_str() == Some("api.unsplash.com")
        && track.port().is_none()
    {
        run.http.track(
            run.http
                .client
                .get(track)
                .header("Authorization", &authorization),
        );
    }
    let asset = run
        .http
        .photo(run.http.client.get(url))
        .map_err(|e| e.to_string())?;
    Ok(photo(
        run,
        Photo::Unsplash {
            photographer: text(&selected["user"]["name"]).into(),
        },
        asset,
    ))
}
