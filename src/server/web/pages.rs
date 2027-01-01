//! Adapt the 0.5 Jinja views to plain, eagerly projected records.
use super::*;
use axum::response::Html;
use minijinja::{Environment, value::Kwargs};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

fn url(endpoint: String, args: Kwargs) -> String {
    let arg = |key: &str| {
        args.get::<minijinja::Value>(key)
            .unwrap_or_default()
            .to_string()
    };
    let key = arg("frame_id");
    let file = arg("filename");
    match endpoint.as_str() {
        "frames.manage_frames" => "/manage_frames".into(),
        "frames.edit_frame_settings" => format!("/frames/{key}/settings"),
        "frames.edit_playlist" => format!("/frames/{key}/playlist"),
        "frames.view_frame" => format!("/frame/{key}"),
        "photos.serve_photo" => format!("/photos/{file}"),
        "photos.serve_thumbnail" => format!("/photos/thumbnails/{file}"),
        "playlists.manage_playlists" => "/playlists".into(),
        "playlists.edit_custom_playlist" => format!("/playlists/{}/edit", arg("playlist_id")),
        "static" => format!("/static/{file}"),
        _ => "/".into(),
    }
}
fn cut(s: &mut String, start: &str, end: &str) {
    if let Some(a) = s.find(start)
        && let Some(b) = s[a..].find(end)
    {
        s.replace_range(a..a + b, "");
    }
}
fn adapt(name: &str, source: &str) -> String {
    let mut s = source.replace("\r\n", "\n");
    match name {
        "integrations" => {
            cut(
                &mut s,
                "{% include 'partials/integrations/google",
                "{% endblock %}",
            );
            s = s.replacen("{% endblock %}", "</div>{% endblock %}", 1);
            if let Some(i) = s.find("// Load Google Photos status") {
                s.truncate(i);
                s.push_str("});</script>{% endblock %}");
            }
        }
        "plugins" => {
            cut(
                &mut s,
                "<!-- ── System requirements",
                "<!-- ── Available plugins",
            );
            cut(&mut s, "// ── Playwright status", "// ── Catalog");
            s = s
                .replace("checkPlaywright();", "")
                .replace("Re-scan plugins directory", "Refresh catalog");
        }
        "partials/settings/frame_display" => cut(
            &mut s,
            "<label for=\"colorMap\"",
            "</div>\n\n        <div class=\"preview-section\">",
        ),
        "edit_settings" => {
            cut(
                &mut s,
                "function updateColorCount",
                "function previewFrameSettings",
            );
            s = s
                .replace("updateColorCount();", "")
                .replace("updateColorPreview();", "");
        }
        "view_frame" => {
            cut(&mut s, "function preloadNextImage", "function refreshFrame");
            s = s.replace("setTimeout(preloadNextImage, 5000);", "");
            cut(
                &mut s,
                "if (photoFilename.endsWith('.mp4')",
                "// Create new image element",
            );
            s = s.replace(
                "// Create new image element",
                "{ // Create new image element",
            );
        }
        _ => (),
    }
    for (a, b) in [
        ("playlist.entries.limit(4).all()", "playlist.entries[:4]"),
        ("playlist.entries.limit(3).all()", "playlist.entries[:3]"),
        (".entries.count()", ".photo_count"),
        ("get_flashed_messages(with_categories=true)", "[]"),
        ("frame.get_status(now)", "frame.status"),
        ("if frame.get_status else", "if frame.status else"),
        (
            "Photo.query.get(frame.current_photo_id)",
            "frame.current_photo",
        ),
        ("get_next_photo(frame.id)", "frame.next_photo"),
        (
            "(now - frame.last_wake_time).total_seconds()",
            "(frame.age * 60)",
        ),
        (
            "(frame.next_wake_time - now).total_seconds()",
            "(frame.due * 60)",
        ),
        (".strftime('%H:%M:%S')", "[11:19]"),
        (".strftime('%H:%M')", "[11:16]"),
        (".strftime('%b %d, %Y')", "[:10]"),
        ("frame.last_wake_time.timestamp() * 1000", "frame.last_ms"),
        ("=== \"True\"", "=== \"true\""),
        (".isoformat()", ""),
        ("photo_playlists.get(photo.id, [])", "photo.playlists"),
        ("'%02d:00'|format(hour)", "hour|hour"),
        ("image/*,video/*", "image/*"),
        ("<option value=\"video\">Videos Only</option>", ""),
        ("Python Version", "PFA Version"),
    ] {
        s = s.replace(a, b);
    }
    s
}
static VIEWS: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env.add_function("url_for", url);
    env.add_filter("hour", |h: i32| format!("{h:02}:00"));
    env.add_filter("from_json", |s: String| -> minijinja::Value {
        minijinja::Value::from_serialize(serde_json::from_str::<Value>(&s).unwrap_or_default())
    });
    macro_rules! load{($($n:literal),*)=>{$(env.add_template_owned(concat!($n,".html"),adapt($n,include_str!(concat!("../../../templates/",$n,".html")))).expect($n);)*};}
    load!(
        "base",
        "manage_frames",
        "view_frame",
        "edit_playlist",
        "edit_settings",
        "info",
        "upload",
        "playlists/manage",
        "playlists/edit",
        "integrations",
        "plugins",
        "partials/frames/add_frame_modal",
        "partials/frames/frame_card",
        "partials/photo_edit_modal",
        "partials/gallery/filter_bar",
        "partials/gallery/bulk_actions",
        "partials/gallery/photo_grid",
        "partials/settings/frame_general",
        "partials/settings/frame_sleep",
        "partials/settings/frame_display",
        "partials/settings/frame_panel",
        "partials/integrations/mqtt"
    );
    env
});
pub fn show(db: &Connection, root: &Path, path: &[&str], d: &Value) -> Result<Response> {
    let tx = db.unchecked_transaction()?;
    let mut ctx = json!({"version":env!("CARGO_PKG_VERSION"),"dark_mode":false,"server_settings":{"timezone":"UTC"},"mqtt_settings":{"port":1883},"discovered":[]});
    let settings = system::settings();
    ctx["server_settings"] = settings.clone();
    ctx.as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    if path == ["integrations"] {
        let (_, mqtt) = crate::lan::api("GET", "/integrations", d);
        if let Some(values) = mqtt.as_object() {
            ctx.as_object_mut().unwrap().extend(values.clone());
        }
    }
    if path == ["manage_frames"] {
        ctx["discovered"] = crate::lan::api("GET", "/api/discovered_frames", d).1;
    }
    let mut frames = frames::list(db)?;
    if path == ["manage_frames"] && d["format"] == "json" {
        return Ok(ok(json!({"frames":frames})));
    }
    let mut lists = albums::list(db)?;
    if matches!(path, ["playlists" | "upload" | "manage_frames"]) {
        for l in &mut lists {
            let previews = rows(
                db,
                "SELECT p.id,p.filename,p.thumbnail FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=? ORDER BY e.\"order\",e.id LIMIT 4",
                [id(&l["id"])?],
            )?;
            l["recent_photos"] = json!(previews);
            l["entries"] = json!(
                previews
                    .iter()
                    .map(|p| json!({"photo":p}))
                    .collect::<Vec<_>>()
            );
        }
    }
    if path == ["manage_frames"] {
        for f in &mut frames {
            let list = lists.iter().find(|l| l["id"] == f["playlist_id"]);
            f["playlist"] = json!(list);
            let items = frames::entries(db, &f["playlist_id"])?;
            frames::snapshot(db, f, &items)?;
        }
    }
    let view = match path {
        ["manage_frames" | "integrations" | "plugins"] => path[0],
        ["info"] => {
            let mut stats = one(
                db,
                "SELECT count(*) total, count(f.bytes) known, coalesce(sum(f.bytes),0) bytes FROM pfa_stills p LEFT JOIN pfa_files f ON f.filename=p.filename",
                [],
            )?;
            let bytes = stats["bytes"].as_f64().unwrap_or_default();
            let n = stats["total"].as_f64().unwrap_or_default();
            if stats["known"] == stats["total"] {
                stats["total_size"] = json!(format!("{:.1} MiB", bytes / 1048576.));
                stats["avg_size"] = json!(format!("{:.1} KiB", bytes / n.max(1.) / 1024.));
            } else {
                stats["total_size"] = json!("Pending");
                stats["avg_size"] = json!("Pending");
            }
            ctx["photos"] = stats;
            ctx["system"] = json!({"python_version":env!("CARGO_PKG_VERSION"),"uptime":"—","memory_usage":0,"cpu_usage":0});
            system::info(&mut ctx, root);
            ctx["timezones"] = json!(
                chrono_tz::TZ_VARIANTS
                    .iter()
                    .map(|tz| tz.name())
                    .collect::<Vec<_>>()
            );
            "info"
        }
        ["playlists"] => "playlists/manage",
        ["upload"] => {
            let mut photos = rows(
                db,
                "SELECT * FROM pfa_stills ORDER BY uploaded_at DESC,id DESC",
                [],
            )?;
            let mut memberships: HashMap<i64, Vec<i64>> = HashMap::new();
            for row in rows(
                db,
                "SELECT photo_id,playlist_id FROM playlist_entry WHERE playlist_id IS NOT NULL",
                [],
            )? {
                memberships
                    .entry(id(&row["photo_id"])?)
                    .or_default()
                    .push(id(&row["playlist_id"])?);
            }
            for p in &mut photos {
                p["playlists"] = json!(memberships.remove(&id(&p["id"])?).unwrap_or_default());
            }
            lists = lists
                .into_iter()
                .map(|l| json!({"playlist":l,"recent_photos":l["recent_photos"]}))
                .collect();
            ctx["photos"] = json!(photos);
            "upload"
        }
        ["frame", key] | ["frames", key, _] => {
            let mut f = frames
                .iter()
                .find(|v| v["id"] == *key)
                .cloned()
                .ok_or(MISSING)?;
            let items = frames::entries(db, &f["playlist_id"])?;
            frames::snapshot(db, &mut f, &items)?;
            ctx["current_photo"] = if f["current_photo"].is_null() {
                json!(items.first())
            } else {
                f["current_photo"].clone()
            };
            ctx["next_wake_time"] = f["next_ms"].clone();
            ctx["sleep_interval_ms"] =
                json!((f["sleep_interval"].as_f64().unwrap_or(5.) * 60000.) as i64);
            for k in ["deep_sleep_start", "deep_sleep_end"] {
                if let Some(h) = f[k].as_i64() {
                    f[k] = json!((h + system::offset()).rem_euclid(24));
                }
            }
            ctx["frame"] = f;
            match path.last() {
                Some(&"settings") => {
                    let recipe = crate::server::profiles::Recipe::load(db, key)?;
                    ctx["render"] = json!(recipe.settings);
                    ctx["palettes"] = json!(
                        crate::render::PRESETS.map(|(id, label, _)| json!({"id":id,"label":label}))
                    );
                    "edit_settings"
                }
                Some(&"playlist") => {
                    editor(db, &mut ctx, items)?;
                    "edit_playlist"
                }
                _ => "view_frame",
            }
        }
        ["playlists", key, "edit"] => {
            let p = key.parse::<i64>().map_err(|_| MISSING)?;
            ctx["playlist"] = lists
                .iter()
                .find(|l| l["id"] == p)
                .cloned()
                .ok_or(MISSING)?;
            editor(db, &mut ctx, frames::entries(db, &json!(p))?)?;
            "playlists/edit"
        }
        _ => return Err(MISSING),
    };
    ctx["playlists"] = json!(lists);
    ctx["frames"] = json!(frames);
    tx.commit()?;
    Ok(Html(VIEWS.get_template(&format!("{view}.html"))?.render(ctx)?).into_response())
}
fn editor(db: &Connection, ctx: &mut Value, items: Vec<Value>) -> Result<()> {
    let ids: HashSet<_> = items.iter().map(|p| p["id"].as_i64()).collect();
    let mut bench = rows(
        db,
        "SELECT * FROM pfa_stills ORDER BY uploaded_at DESC,id DESC",
        [],
    )?;
    bench.retain(|p| !ids.contains(&p["id"].as_i64()));
    ctx["bench_photos"] = json!(bench);
    ctx["playlist_photos"] = json!(items);
    Ok(())
}
