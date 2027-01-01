use super::{Content, Run, Snapshot, list, text};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
pub(super) struct Weather {
    pub place: String,
    pub updated: String,
    pub temperature: String,
    pub feels: String,
    pub description: String,
    pub icon: String,
    pub stats: [String; 6],
    pub days: Vec<Day>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Day {
    pub weekday: String,
    pub high: String,
    pub low: String,
    pub icon: String,
}

fn daily(forecast: &Value, offset: FixedOffset, today: NaiveDate, unit: &str) -> Vec<Day> {
    let mut groups = BTreeMap::new();
    for slot in list(&forecast["list"]) {
        let Some(dt) = slot["dt"]
            .as_i64()
            .and_then(|t| DateTime::from_timestamp(t, 0))
        else {
            continue;
        };
        let date = dt.with_timezone(&offset).date_naive();
        if date <= today {
            continue;
        }
        let Some(temp) = slot["main"]["temp"].as_f64() else {
            continue;
        };
        let icon = text(&slot["weather"][0]["icon"]);
        let (hi, lo, choice) = groups.entry(date).or_insert((temp, temp, icon));
        *hi = hi.max(temp);
        *lo = lo.min(temp);
        if icon.ends_with('d') {
            *choice = icon;
        }
    }
    groups
        .into_iter()
        .take(5)
        .map(|(date, (hi, lo, icon))| Day {
            weekday: date.format("%a").to_string(),
            high: format!("{hi:.0}{unit}"),
            low: format!("{lo:.0}{unit}"),
            icon: icon.into(),
        })
        .collect()
}

pub(super) fn weather_dashboard(run: &Run) -> Result<Snapshot, String> {
    let units = run.field("units");
    // OpenWeather does the temperature and speed conversions; visibility is
    // always returned in metres, irrespective of units.
    let (unit, speed) = match units {
        "imperial" => ("°F", "mph"),
        "standard" => ("K", "m/s"),
        _ => ("°C", "m/s"),
    };
    let location = run
        .field("location")
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>();
    let fetch = |name: &str| {
        let mut req = run
            .http
            .client
            .get(format!("https://api.openweathermap.org/data/2.5/{name}"))
            .query(&[("appid", run.field("api_key")), ("units", units)]);
        req = match location.as_slice() {
            [lat, lon]
                if location
                    .iter()
                    .all(|s| s.parse::<f64>().is_ok_and(f64::is_finite)) =>
            {
                req.query(&[("lat", lat), ("lon", lon)])
            }
            _ => req.query(&[("q", location.join(","))]),
        };
        if name == "forecast" {
            req = req.query(&[("cnt", 40)]);
        }
        run.http.json(req)
    };
    let now = fetch("weather")?;
    let main = &now["main"];
    let temp = main["temp"].as_f64().ok_or("Missing current temperature")?;
    let forecast = fetch("forecast")?;
    let offset = now["timezone"]
        .as_i64()
        .and_then(|tz| i32::try_from(tz).ok())
        .and_then(FixedOffset::east_opt)
        .unwrap_or_else(|| FixedOffset::east_opt(0).unwrap());
    let local = run.now.with_timezone(&offset);
    let time = |key: &str| {
        now["sys"][key]
            .as_i64()
            .and_then(|t| DateTime::<Utc>::from_timestamp(t, 0))
            .map(|d| d.with_timezone(&offset).format("%H:%M").to_string())
            .unwrap_or_else(|| "–".into())
    };
    let stat = |v: &Value, suffix: &str| {
        v.as_f64()
            .map(|n| format!("{n:.0}{suffix}"))
            .unwrap_or_else(|| "–".into())
    };
    let city = now["name"].as_str().unwrap_or(run.field("location"));
    let country = text(&now["sys"]["country"]);
    let weather = Weather {
        place: if country.is_empty() {
            city.to_owned()
        } else {
            format!("{city}, {country}")
        },
        updated: local.format("Updated %H:%M local").to_string(),
        temperature: format!("{temp:.0}{unit}"),
        feels: stat(&main["feels_like"], unit),
        description: text(&now["weather"][0]["description"]).into(),
        icon: text(&now["weather"][0]["icon"]).into(),
        stats: [
            stat(&main["humidity"], "%"),
            stat(&now["wind"]["speed"], &format!(" {speed}")),
            stat(&main["pressure"], " hPa"),
            now["visibility"]
                .as_f64()
                .map(|n| format!("{:.1} km", n / 1000.))
                .unwrap_or_else(|| "–".into()),
            time("sunrise"),
            time("sunset"),
        ],
        days: daily(&forecast, offset, local.date_naive(), unit),
    };
    Ok(run.freeze(Content::Weather(Box::new(weather))))
}
