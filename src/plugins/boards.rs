use super::{Content, Run, Snapshot, list, text};
use chrono::Datelike;
use chrono_tz::Tz;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
pub(super) struct Board {
    pub kicker: String,
    pub title: String,
    pub subtitle: String,
    pub rows: Vec<Row>,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Row {
    Headline {
        source: String,
        title: String,
    },
    Product {
        name: String,
        tagline: String,
        meta: String,
    },
    Event {
        year: i64,
        text: String,
    },
    Game {
        away: Team,
        home: Team,
        state: String,
        detail: String,
    },
}
#[derive(Serialize, Deserialize)]
pub(super) struct Team {
    pub code: String,
    pub name: String,
    pub score: String,
    pub won: bool,
}

pub(super) fn clock(run: &Run) -> Result<Snapshot, String> {
    let zone = run.field("timezone").parse::<Tz>().unwrap_or(Tz::UTC);
    let local = run.now.with_timezone(&zone);
    Ok(run.freeze(Content::Clock {
        time: local.format("%H:%M").to_string(),
        date: local.format("%A, %B %-d").to_string(),
        zone: zone.to_string(),
    }))
}

pub(super) fn news_headlines(run: &Run) -> Result<Snapshot, String> {
    let count = run.count("num_headlines", 20);
    let category = run.field("category");
    let request = run
        .http
        .client
        .get("https://newsapi.org/v2/top-headlines")
        .query(&[
            ("country", run.field("country")),
            ("category", category),
            ("pageSize", &count.to_string()),
        ])
        .header("X-Api-Key", run.field("api_key"));
    let data = run.http.json(request)?;
    let rows: Vec<_> = list(&data["articles"])
        .iter()
        .filter(|a| !text(&a["title"]).is_empty())
        .take(count)
        .map(|a| Row::Headline {
            source: text(&a["source"]["name"]).into(),
            title: text(&a["title"]).into(),
        })
        .collect();
    if rows.is_empty() {
        return Err("No articles returned by NewsAPI".into());
    }
    Ok(run.freeze(Content::Board(Board {
        kicker: category.to_uppercase(),
        title: "Today's Headlines".into(),
        subtitle: run.updated(),
        rows,
    })))
}

const QUERY: &str = "query TodaysPosts($first: Int!) {
    posts(first: $first, order: VOTES) {
        edges { node { name tagline votesCount commentsCount topics { edges { node { name } } } } }
    }
}";
pub(super) fn product_hunt(run: &Run) -> Result<Snapshot, String> {
    let count = run.count("num_products", 20);
    let request = run
        .http
        .client
        .post("https://api.producthunt.com/v2/api/graphql")
        .bearer_auth(run.field("access_token"))
        .json(&json!({"query":QUERY,"variables":{"first":count}}));
    let data = run.http.json(request)?;
    if !list(&data["errors"]).is_empty() {
        return Err("Product Hunt returned a GraphQL error".into());
    }
    let rows: Vec<_> = list(&data["data"]["posts"]["edges"])
        .iter()
        .take(count)
        .map(|edge| {
            let product = &edge["node"];
            let mut meta = format!(
                "{} votes   ·   {} comments",
                product["votesCount"].as_u64().unwrap_or(0),
                product["commentsCount"].as_u64().unwrap_or(0)
            );
            for tag in list(&product["topics"]["edges"]).iter().take(3) {
                meta.push_str("   ·   ");
                meta.push_str(text(&tag["node"]["name"]));
            }
            Row::Product {
                name: text(&product["name"]).into(),
                tagline: text(&product["tagline"]).into(),
                meta,
            }
        })
        .collect();
    if rows.is_empty() {
        return Err("No products returned by Product Hunt".into());
    }
    Ok(run.freeze(Content::Board(Board {
        kicker: "PRODUCT HUNT".into(),
        title: "Today's Products".into(),
        subtitle: format!("{}   ·   {}", run.now.format("%B %-d, %Y"), run.updated()),
        rows,
    })))
}

pub(super) fn this_day_in_history(run: &Run) -> Result<Snapshot, String> {
    let day = run.now.day();
    let url = format!(
        "https://en.wikipedia.org/api/rest_v1/feed/onthisday/events/{}/{day}",
        run.now.month()
    );
    let data = run.http.json(run.http.client.get(url))?;
    let mut events: Vec<_> = list(&data["events"])
        .iter()
        .filter(|e| !text(&e["text"]).is_empty())
        .collect();
    if events.is_empty() {
        return Err("Wikipedia returned no events".into());
    }
    events.shuffle(&mut rand::rng());
    events.truncate(run.count("num_events", 15));
    events.sort_by_key(|e| e["year"].as_i64());
    let rows = events
        .into_iter()
        .map(|e| Row::Event {
            year: e["year"].as_i64().unwrap_or_default(),
            text: text(&e["text"]).into(),
        })
        .collect();
    let suffix = match day {
        1 | 21 | 31 => "st",
        2 | 22 => "nd",
        3 | 23 => "rd",
        _ => "th",
    };
    Ok(run.freeze(Content::Board(Board {
        kicker: "ON THIS DAY IN HISTORY".into(),
        title: format!("{}{suffix}", run.now.format("%B %-d")),
        subtitle: format!("{}   ·   Notable events throughout history", run.now.year()),
        rows,
    })))
}

fn team(competitors: &[Value], side: &str) -> Team {
    let t = competitors
        .iter()
        .find(|t| t["homeAway"] == side)
        .unwrap_or(&Value::Null);
    let score = match &t["score"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "–".into(),
    };
    Team {
        code: t["team"]["abbreviation"].as_str().unwrap_or("???").into(),
        name: text(&t["team"]["shortDisplayName"]).into(),
        score,
        won: t["winner"] == true,
    }
}

pub(super) fn sports_scores(run: &Run) -> Result<Snapshot, String> {
    let league = run.field("league");
    let path = match league {
        "NFL" => "football/nfl",
        "MLB" => "baseball/mlb",
        "NHL" => "hockey/nhl",
        "Premier League" => "soccer/eng.1",
        "MLS" => "soccer/usa.1",
        "La Liga" => "soccer/esp.1",
        "Serie A" => "soccer/ita.1",
        "Bundesliga" => "soccer/ger.1",
        "Champions League" => "soccer/uefa.champions",
        _ => "basketball/nba",
    };
    let data = run.http.json(run.http.client.get(format!(
        "https://site.api.espn.com/apis/site/v2/sports/{path}/scoreboard"
    )))?;
    let rows = data["events"]
        .as_array()
        .ok_or("Invalid ESPN scoreboard")?
        .iter()
        .take(run.count("num_games", 20))
        .map(|event| {
            let competitors = list(&event["competitions"][0]["competitors"]);
            let status = &event["status"]["type"];
            Row::Game {
                away: team(competitors, "away"),
                home: team(competitors, "home"),
                state: text(&status["state"]).into(),
                detail: status["shortDetail"]
                    .as_str()
                    .unwrap_or(text(&status["detail"]))
                    .into(),
            }
        })
        .collect();
    Ok(run.freeze(Content::Board(Board {
        kicker: league.to_uppercase(),
        title: "Sports Scores".into(),
        subtitle: run.updated(),
        rows,
    })))
}
