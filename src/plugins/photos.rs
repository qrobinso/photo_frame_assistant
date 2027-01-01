use super::{Content, Run, Snapshot, http::Error, list, text};
use chrono::{Datelike, Local};
use rand::seq::{IndexedRandom, SliceRandom};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
pub(super) enum Photo {
    FrontPage,
    Immich,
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

fn assets(value: &Value) -> Vec<String> {
    let a = value.get("assets").unwrap_or(value);
    list(a.get("items").unwrap_or(a))
        .iter()
        .filter(|item| {
            item.get("type").is_none() || text(&item["type"]).eq_ignore_ascii_case("image")
        })
        .map(|item| text(&item["id"]))
        .filter(|id| valid_id(id))
        .map(str::to_owned)
        .collect()
}

fn immich_server(input: &str) -> Result<String, String> {
    const INVALID: &str = "Invalid Immich server URL";
    // URL parsing accepts empty ports, extra slashes and backslashes. Check
    // the supplied authority before any such normalization can change hosts.
    let (scheme, rest) = input.split_once("://").unzip();
    let authority = rest.unwrap_or(input).split('/').next().unwrap_or_default();
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains('@')
        || input.contains('\\')
        || input.chars().any(char::is_control)
    {
        return Err(INVALID.into());
    }
    let url = if let Some(scheme) = scheme {
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return Err(INVALID.into());
        }
        Url::parse(input)
    } else {
        // Keep support for a bare hostname or IP with an optional port.
        let name = authority
            .split_once(':')
            .map_or(authority, |(name, _)| name);
        if name.eq_ignore_ascii_case("https") || name.eq_ignore_ascii_case("http") {
            return Err(INVALID.into());
        }
        Url::parse(&format!("http://{input}"))
    }
    .map_err(|_| INVALID)?;
    if !url.has_host()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(INVALID.into());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub(super) fn immich(run: &Run) -> Result<Snapshot, String> {
    let key = run.field("api_key");
    let server = immich_server(run.field("server_url"))?;
    let get = |path: &str| {
        run.http
            .client
            .get(format!("{server}/api/{path}"))
            .header("x-api-key", key)
    };
    let album = |id: &str| -> Result<Vec<String>, String> {
        if !valid_id(id) {
            return Err("Invalid Immich album ID".into());
        }
        Ok(assets(&run.http.json(get(&format!("albums/{id}")))?))
    };
    let source = run.field("source_id");
    let candidates = match run.field("source_type") {
        "person" | "album" if source.is_empty() => {
            return Err("An album or person ID is required".into());
        }
        "album" => album(source)?,
        "person" => assets(
            &run.http.json(
                run.http
                    .client
                    .post(format!("{server}/api/search/metadata"))
                    .header("x-api-key", key)
                    .json(&json!({"personIds":[source],"size":50,"page":1,"order":"desc"})),
            )?,
        ),
        "random" => {
            let data = run.http.json(get("albums"))?;
            let mut albums: Vec<_> = list(&data)
                .iter()
                .filter(|a| a["assetCount"] != 0 && valid_id(text(&a["id"])))
                .collect();
            albums.shuffle(&mut rand::rng());
            let mut found = Vec::new();
            // Bound network work even on a server with many stale albums.
            for item in albums.iter().take(12) {
                found = album(text(&item["id"]))?;
                if !found.is_empty() {
                    break;
                }
            }
            found
        }
        _ => return Err("Invalid Immich photo source".into()),
    };
    let id = candidates
        .choose(&mut rand::rng())
        .ok_or("No photos found in Immich")?;
    let original = run.http.photo(get(&format!("assets/{id}/original")));
    // Keep the same selected asset and credentials when the original needs
    // an unavailable codec or exceeds the host's compressed image limit.
    let asset = match original {
        Ok(data) if crate::render::decode(&data).is_ok() => data,
        Ok(_) | Err(Error::Size) => run
            .http
            .photo(get(&format!("assets/{id}/thumbnail?size=preview")))
            .map_err(|e| e.to_string())?,
        Err(e) => return Err(e.to_string()),
    };
    Ok(photo(run, Photo::Immich, asset))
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
