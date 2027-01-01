//! Management requests made by the existing frame during a wake.
use super::{DeliveryError, now_ms};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::Timelike;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

fn id(data: &Value) -> Option<&str> {
    data["device_id"].as_str().filter(|id| !id.is_empty())
}

fn count(db: &Connection, id: &str) -> rusqlite::Result<i64> {
    db.query_row("SELECT count(*) FROM photo_frame f JOIN playlist_entry e ON e.playlist_id=f.playlist_id
        JOIN photo p ON p.id=e.photo_id WHERE f.id=?1 AND lower(trim(coalesce(p.media_type,'photo')))!='video'
        AND lower(substr(p.filename,-4)) NOT IN ('.mp4','.mov')",[id],|row|row.get(0))
}

fn capabilities(data: &Value) -> Option<String> {
    data.get("capabilities")
        .filter(|v| !v.is_null())
        .map(Value::to_string)
}

pub fn register(db: &mut Connection, data: &Value) -> Result<Response, DeliveryError> {
    let Some(id) = id(data) else {
        return Ok(error(StatusCode::BAD_REQUEST, "No device_id provided"));
    };
    let properties = &data["properties"];
    if !properties.is_null() && !properties.is_object() {
        return Ok(error(StatusCode::BAD_REQUEST, "Invalid properties"));
    }
    let tx = db.transaction()?;
    let current = tx
        .query_row(
            "SELECT name,playlist_id FROM photo_frame WHERE id=?1",
            [id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    let default_name = data["name"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Device {id}"));
    let (name, playlist) = current.unwrap_or_default();
    let name = name.unwrap_or(default_name);
    if playlist.is_none() {
        let base = format!("{name} Playlist");
        let mut candidate = base.clone();
        let mut suffix = 1;
        while tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM playlist WHERE name=?1)",
            [&candidate],
            |r| r.get::<_, bool>(0),
        )? {
            suffix += 1;
            candidate = format!("{base} ({suffix})");
        }
        tx.execute("INSERT INTO playlist(name,created_at,updated_at) VALUES(?1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",[candidate])?;
        let playlist = tx.last_insert_rowid();
        tx.execute("INSERT INTO photo_frame(id,name,playlist_id,frame_type,sleep_interval,orientation,
            shuffle_enabled,deep_sleep_enabled,snap_to_hour,contrast_factor,saturation,blue_adjustment,padding,overshoot_guard_enabled)
            VALUES(?1,?2,?3,'physical',30,'portrait',0,0,0,1,100,0,0,1)
            ON CONFLICT(id) DO UPDATE SET playlist_id=excluded.playlist_id",params![id,name,playlist])?;
    }
    // Keep operator-owned fields and omitted properties untouched.
    tx.execute("UPDATE photo_frame SET manufacturer=coalesce(?2,manufacturer),model=coalesce(?3,model),
        hardware_rev=coalesce(?4,hardware_rev),firmware_rev=coalesce(?5,firmware_rev),
        screen_resolution=coalesce(?6,screen_resolution),aspect_ratio=coalesce(?7,aspect_ratio),
        os=coalesce(?8,os),battery_level=coalesce(?9,battery_level),capabilities=coalesce(?10,capabilities)
        WHERE id=?1 AND (
          (?2 IS NOT NULL AND manufacturer IS NOT ?2) OR (?3 IS NOT NULL AND model IS NOT ?3)
          OR (?4 IS NOT NULL AND hardware_rev IS NOT ?4) OR (?5 IS NOT NULL AND firmware_rev IS NOT ?5)
          OR (?6 IS NOT NULL AND screen_resolution IS NOT ?6) OR (?7 IS NOT NULL AND aspect_ratio IS NOT ?7)
          OR (?8 IS NOT NULL AND os IS NOT ?8) OR (?9 IS NOT NULL AND battery_level IS NOT ?9)
          OR (?10 IS NOT NULL AND capabilities IS NOT ?10))",
        params![id,properties["manufacturer"].as_str(),properties["model"].as_str(),
        properties["hardware_rev"].as_str(),properties["firmware_rev"].as_str(),properties["screen_resolution"].as_str(),
        properties["aspect_ratio"].as_str(),properties["os"].as_str(),properties["battery_level"].as_f64(),capabilities(properties)])?;
    tx.execute(
        "INSERT INTO event_log(frame_id,event_type,source,timestamp,details)
        VALUES(?1,'connection','frame',CURRENT_TIMESTAMP,json_object('name',?2))",
        params![id, name],
    )?;
    let n = count(&tx, id)?;
    tx.commit()?;
    Ok(Json(json!({"message":"Frame registered successfully","playlist_count":n,"has_photos":n>0,"show_welcome":n==0})).into_response())
}

pub fn diagnostic(db: &Connection, data: &Value) -> Result<Response, DeliveryError> {
    let Some(id) = id(data) else {
        return Ok(error(StatusCode::BAD_REQUEST, "Missing device_id"));
    };
    let changed=db.execute("UPDATE photo_frame SET last_wake_time=CURRENT_TIMESTAMP,last_diagnostic=CURRENT_TIMESTAMP,
        diagnostics=?2,battery_level=coalesce(?3,battery_level),next_wake_time=coalesce(datetime(?4),next_wake_time),
        capabilities=coalesce(?5,capabilities) WHERE id=?1",params![id,data.to_string(),data["battery_level"].as_f64(),
        data["next_wake"].as_str(),capabilities(data)])?;
    if changed == 0 {
        return Ok(error(StatusCode::NOT_FOUND, "Device not found"));
    }
    Ok(Json(json!({"message":"Diagnostic info updated"})).into_response())
}

// Aim for local multiples of the interval. If one is almost due, the board's
// clock ran fast and it just woke for it, so wait for the one after.
fn snap(base: f64, minute: f64) -> f64 {
    if base < 60. {
        return base;
    }
    let step = (base / 60.).round() * 60.;
    let wait = step - minute.rem_euclid(step);
    if wait < step / 10. { wait + step } else { wait }
}

// How early a board's clock wakes it, as a share of the planned sleep. None for
// anything but a timed wake, such as a reset, a retry or a long outage.
fn pace(planned: i64, early: i64, old: Option<f64>) -> Option<f64> {
    let limit = planned / 10;
    (planned > 0 && early <= limit && -early <= limit.max(120))
        .then(|| (early as f64 / planned as f64).max(old.unwrap_or(0.) * 0.8))
}

// Hours are UTC. Check the present and the next normal wake, including a
// window that crosses midnight. A wake already at the end is allowed.
fn interval(base: f64, start: Option<i32>, end: Option<i32>, minute: f64) -> (f64, &'static str) {
    if let (Some(start), Some(end)) = (start, end) {
        let start = f64::from(start) * 60.;
        let end = f64::from(end) * 60.;
        for wake in [minute, minute + base] {
            let t = wake.rem_euclid(1440.);
            let asleep = if start < end {
                t >= start && t < end
            } else {
                t >= start || t < end
            };
            if asleep {
                let remain = if end > t { end - t } else { 1440. + end - t };
                let duration = wake - minute + remain;
                if duration > base {
                    return (duration, "Frame is in deep sleep mode");
                }
                break;
            }
        }
    }
    let rounded = (base * 10.).round_ties_even() / 10.;
    if rounded < 1. {
        (1., "Using frame's default interval (adjusted to minimum)")
    } else {
        (rounded, "Using frame's default interval")
    }
}

pub fn settings(db: &mut Connection, id: &str) -> Result<Response, DeliveryError> {
    if id.is_empty() {
        return Ok(error(StatusCode::BAD_REQUEST, "Missing device_id"));
    }
    let now = now_ms();
    let tx = db.transaction()?;
    let result=tx.query_row("SELECT coalesce(sleep_interval,5),coalesce(deep_sleep_enabled,0),
        deep_sleep_start,deep_sleep_end,orientation,coalesce(shuffle_enabled,0),current_photo_id,
        coalesce(contrast_factor,1),coalesce(saturation,100),coalesce(blue_adjustment,0),
        strftime('%Y-%m-%d %H:%M:%S UTC',?2/1000,'unixepoch'),coalesce(snap_to_hour,0) FROM photo_frame WHERE id=?1",
        params![id,now],|r|{
            let enabled=r.get::<_,bool>(1)?;
            let start=r.get::<_,Option<i32>>(2)?;
            let end=r.get::<_,Option<i32>>(3)?;
            let mut base=r.get(0)?;
            if r.get::<_,bool>(11)? {
                let local=chrono::DateTime::from_timestamp_millis(now).unwrap_or_default().with_timezone(&super::web::system::timezone());
                base=snap(base,f64::from(local.num_seconds_from_midnight())/60.);
            }
            let (sleep,reason)=interval(base,start.filter(|_|enabled),end,(now%86_400_000) as f64/60_000.);
            Ok((sleep,json!({
                "sleep_interval":sleep,"sleep_reason":reason,"next_sync":null,
                "orientation":r.get::<_,Option<String>>(4)?,"shuffle_enabled":r.get::<_,bool>(5)?,
                "current_photo_id":r.get::<_,Option<i64>>(6)?,"deep_sleep_enabled":enabled,
                "deep_sleep_start":start,"deep_sleep_end":end,"timezone":super::web::system::timezone().name(),
                "server_time":r.get::<_,String>(10)?,
                "image_settings":{"contrast_factor":r.get::<_,f64>(7)?,"saturation":r.get::<_,i64>(8)?,"blue_adjustment":r.get::<_,i64>(9)?}
            })))
        }).optional()?;
    let Some((sleep, mut fields)) = result else {
        return Ok(error(StatusCode::NOT_FOUND, "Device not found"));
    };
    let n = count(&tx, id)?;
    fields["playlist_count"] = json!(n);
    fields["has_photos"] = json!(n > 0);
    fields["show_welcome"] = json!(n == 0);
    // Compare with the previous plan before replacing it.
    let drift = tx.query_row("SELECT unixepoch(next_wake_time)-unixepoch(last_wake_time),unixepoch(next_wake_time)-?2/1000,w.drift
        FROM photo_frame f LEFT JOIN pfa_wake w ON w.frame_id=f.id WHERE f.id=?1", params![id,now], |r| {
        let (planned,early): (Option<i64>,Option<i64>) = (r.get(0)?,r.get(1)?);
        Ok(pace(planned.unwrap_or(0),early.unwrap_or(0),r.get(2)?))
    })?;
    if let Some(drift) = drift {
        tx.execute("INSERT INTO pfa_wake VALUES(?1,?2) ON CONFLICT(frame_id) DO UPDATE SET drift=excluded.drift", params![id, drift])?;
    }
    tx.execute(
        "UPDATE photo_frame SET last_wake_time=datetime(?1/1000,'unixepoch'),
        next_wake_time=datetime(?1/1000+60*?2,'unixepoch') WHERE id=?3",
        params![now, sleep, id],
    )?;
    tx.commit()?;
    Ok(Json(fields).into_response())
}

#[cfg(test)]
mod tests {
    use super::{interval, pace, snap};
    #[test]
    fn only_timed_wakes_teach_the_clock_error() {
        // Planned 1,800 s, arrived 36 s early.
        assert_eq!(pace(1800, 36, None), Some(0.02));
        // Late is safe. A single late wake does not erase an early one.
        assert_eq!(pace(1800, -60, None), Some(0.));
        assert_eq!(pace(300, -45, None), Some(0.));
        assert_eq!(pace(1000, 0, Some(0.5)), Some(0.4));
        // A reset button, a retry in the same wake or a long outage.
        assert_eq!(pace(1800, 1700, None), None);
        assert_eq!(pace(1800, 900, Some(0.02)), None);
        assert_eq!(pace(1800, -7200, None), None);
        assert_eq!(pace(0, 0, None), None);
    }
    #[test]
    fn snapping_lands_on_the_hour_without_a_double_wake() {
        assert_eq!(snap(60., 19. * 60. + 7.), 53.);
        assert_eq!(snap(180., 10. * 60.), 120.);
        assert_eq!(snap(60., 20. * 60.), 60.);
        // A clock that ran two minutes fast must not wake again at 20:00.
        assert_eq!(snap(60., 19. * 60. + 58.), 62.);
        assert_eq!(snap(30., 607.), 30.);
    }
    #[test]
    fn midnight_and_next_wake_use_utc_minutes() {
        let sleep = |minute| interval(30., Some(22), Some(6), minute).0;
        assert_eq!(sleep(23. * 60.), 420.);
        assert_eq!(sleep(21. * 60. + 45.), 495.);
        assert_eq!(sleep(6. * 60.), 30.);
        assert_eq!(sleep(5. * 60. + 45.), 30.);
        assert_eq!(interval(0.3, None, None, 0.).0, 1.);
    }
}
