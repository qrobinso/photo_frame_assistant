//! Compiled plugins. Call from a blocking worker. Fetch once, then reflow
//! the frozen content for each destination without retaining configuration.
mod boards;
mod http;
mod layout;
mod photos;
#[cfg(test)]
mod tests;
mod weather;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{LazyLock, Mutex};

struct Plugin {
    id: &'static str,
    fetch: fn(&Run) -> Result<Snapshot, String>,
    gate: Mutex<()>,
}
impl Plugin {
    const fn new(id: &'static str, fetch: fn(&Run) -> Result<Snapshot, String>) -> Self {
        Self {
            id,
            fetch,
            gate: Mutex::new(()),
        }
    }
}

static PLUGINS: [Plugin; 10] = [
    Plugin::new("clock", boards::clock),
    Plugin::new("front_pages", photos::front_pages),
    Plugin::new("immich", photos::immich),
    Plugin::new("nasa_apod", photos::nasa_apod),
    Plugin::new("news_headlines", boards::news_headlines),
    Plugin::new("product_hunt", boards::product_hunt),
    Plugin::new("sports_scores", boards::sports_scores),
    Plugin::new("this_day_in_history", boards::this_day_in_history),
    Plugin::new("unsplash", photos::unsplash),
    Plugin::new("weather_dashboard", weather::weather_dashboard),
];
static METADATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("catalog.json")).expect("Invalid built-in catalog")
});

pub fn catalog() -> Value {
    Value::Array(PLUGINS.iter().map(|p| METADATA[p.id].clone()).collect())
}
fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}

struct Run<'a> {
    config: Value,
    now: DateTime<Utc>,
    http: http::Http<'a>,
}
impl Run<'_> {
    fn field(&self, key: &str) -> &str {
        text(&self.config[key])
    }
    fn count(&self, key: &str, max: i64) -> usize {
        self.config[key].as_i64().unwrap_or(1).clamp(1, max) as usize
    }
    fn updated(&self) -> String {
        self.now.format("Updated %H:%M UTC").to_string()
    }
    fn freeze(&self, content: Content) -> Snapshot {
        Snapshot {
            revision: REVISION,
            theme: self.field("theme").to_owned(),
            content,
            asset: vec![],
        }
    }
}

// Bump for incompatible snapshot, layout or embedded font changes.
const REVISION: u32 = 1;

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    revision: u32,
    theme: String,
    content: Content,
    /// Store next to the JSON and restore before rendering a photo.
    /// Empty for text dashboards.
    #[serde(skip)]
    pub asset: Vec<u8>,
}
#[derive(Serialize, Deserialize)]
enum Content {
    Clock {
        time: String,
        date: String,
        zone: String,
    },
    Board(boards::Board),
    Weather(Box<weather::Weather>),
    Photo(photos::Photo),
}
impl Snapshot {
    pub fn render(&self, landscape: bool) -> Result<Vec<u8>, String> {
        layout::render(self, landscape, None)
    }
    /// The returned mask is in display orientation, with 255 at glyph pixels
    /// and zero elsewhere. Transform it together with the image for packing.
    pub fn render_with_mask(&self, landscape: bool) -> Result<(Vec<u8>, image::GrayImage), String> {
        let (width, height) = layout::dimensions(landscape);
        let mut mask = image::GrayImage::new(width, height);
        let jpeg = layout::render(self, landscape, Some(&mut mask))?;
        Ok((jpeg, mask))
    }
}

fn normalize(plugin: &Plugin, config: &Value) -> Result<Value, String> {
    let mut cfg = serde_json::json!({});
    for (key, field) in METADATA[plugin.id]["config_schema"]
        .as_object()
        .expect("Missing plugin schema")
    {
        let v = &config[key];
        // Default to all albums only when the source was omitted. A typo in
        // an explicit restriction must never expand the photo selection.
        if plugin.id == "immich" && key == "source_type" && config.get(key).is_some() {
            let source = text(v);
            if !list(&field["options"])
                .iter()
                .any(|option| option == source)
            {
                return Err("Invalid Immich photo source".into());
            }
            cfg[key] = source.into();
            continue;
        }
        let blank = v.as_str().is_some_and(|s| s.trim().is_empty());
        if blank && field["required"] == true {
            return Err(format!("{key} is required"));
        }
        let v = if v.is_null() || blank {
            &field["default"]
        } else {
            v
        };
        if v.is_null() {
            if field["required"] == true {
                return Err(format!("{key} is required"));
            }
            continue;
        }
        cfg[key] = match text(&field["type"]) {
            "integer" => v
                .as_i64()
                .or_else(|| text(v).parse().ok())
                .ok_or_else(|| format!("{key} must be an integer"))?
                .into(),
            "select" if key == "timezone" && text(v).parse::<chrono_tz::Tz>().is_ok() => v.clone(),
            "select" if v.is_string() && !list(&field["options"]).contains(v) => {
                field["default"].clone()
            }
            _ if v.is_string() => v.clone(),
            _ => return Err(format!("{key} must be text")),
        };
    }
    Ok(cfg)
}

fn collect(
    id: &str,
    config: &Value,
    now: DateTime<Utc>,
    send: &http::Transport,
) -> Result<Snapshot, String> {
    let plugin = PLUGINS
        .iter()
        .find(|p| p.id == id)
        .ok_or("Unknown plugin")?;
    let config = normalize(plugin, config)?;
    let client = http::CLIENT.as_ref().map_err(Clone::clone)?;
    let run = Run {
        config,
        now,
        http: http::Http { client, send },
    };
    (plugin.fetch)(&run)
}

pub fn snapshot(id: &str, config: &Value) -> Result<Snapshot, String> {
    let plugin = PLUGINS
        .iter()
        .find(|p| p.id == id)
        .ok_or("Unknown plugin")?;
    // One in-flight fetch per provider. Rendering does not hold this lock.
    let _guard = plugin.gate.lock().unwrap_or_else(|e| e.into_inner());
    collect(id, config, Utc::now(), &http::send)
}
pub fn generate(id: &str, config: &Value) -> Result<Vec<u8>, String> {
    snapshot(id, config)?.render(false)
}
