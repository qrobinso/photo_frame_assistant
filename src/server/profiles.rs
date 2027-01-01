use super::{DeliveryError, Format, Worker, format, playback};
use crate::render::{Profile, Settings};
use axum::{
    Json,
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::io::Cursor;

pub struct Recipe {
    pub config: Value,
    pub settings: Settings,
    pub revision: i64,
    pub counter: u64,
}

impl Recipe {
    pub fn load(db: &Connection, id: &str) -> Result<Self, DeliveryError> {
        let state = db
            .query_row(
                "SELECT config,revision,counter FROM pfa_settings WHERE frame_id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?
            .unwrap_or(("{}".into(), 0, 0));
        let config: Value = serde_json::from_str(&state.0).map_err(|_| DeliveryError::Source)?;
        let mut recipe = Self {
            config,
            revision: state.1,
            counter: state.2 as u64,
            settings: Settings::default(),
        };
        let legacy=db.query_row("SELECT contrast_factor,saturation,blue_adjustment,padding,overshoot_guard_enabled FROM photo_frame WHERE id=?1",[id],|r|Ok(Settings{
            contrast_factor:r.get::<_,Option<f32>>(0)?.unwrap_or(1.),
            saturation:r.get::<_,Option<f32>>(1)?.unwrap_or(100.),
            blue_adjustment:r.get::<_,Option<f32>>(2)?.unwrap_or(0.),
            padding:r.get::<_,Option<u32>>(3)?.unwrap_or(0),
            overshoot_guard_enabled:r.get::<_,Option<bool>>(4)?.unwrap_or(true),..Default::default()
        })).optional()?.unwrap_or_default();
        recipe.settings = legacy;
        if !recipe.apply(&json!({})) {
            return Err(DeliveryError::Source);
        }
        Ok(recipe)
    }
    /// Name the image by its content, so that a board repaints when pixels
    /// change under one photo ID and sleeps through identical ones.
    pub fn tokens(&self) -> bool {
        self.config["tokens"] != false
    }
    pub fn save(&self, db: &Connection, id: &str) -> rusqlite::Result<()> {
        db.execute("INSERT INTO pfa_settings(frame_id,config,revision) VALUES(?1,?2,1) ON CONFLICT(frame_id) DO UPDATE SET config=excluded.config,revision=revision+1",params![id,self.config.to_string()])?;
        Ok(())
    }
    pub fn apply(&mut self, patch: &Value) -> bool {
        let Some(fields) = patch.as_object() else {
            return false;
        };
        for (key, value) in fields {
            if !matches!(key.as_str(), "revision" | "photo_id") {
                self.config[key] = value.clone();
            }
        }
        let mut opts = serde_json::to_value(&self.settings).unwrap();
        for (k, v) in self.config.as_object().unwrap() {
            match k.as_str() {
                "type" if matches!(v.as_str(), Some("compressed" | "epaper" | "epd")) => (),
                "tokens" if v.is_boolean() => (),
                _ => opts[k] = v.clone(),
            }
        }
        if let Ok(settings) = serde_json::from_value::<Settings>(opts)
            && settings.validate().is_ok()
        {
            self.settings = settings;
            true
        } else {
            false
        }
    }
    /// Options saved without a board type fit both, as they share one panel.
    pub fn matches(&self, output: Format) -> bool {
        match output {
            Format::Packed(..) if self.config["type"].is_null() => true,
            Format::Packed(crate::render::Panel::Waveshare, _) => {
                self.config["type"] == "compressed"
            }
            Format::Packed(crate::render::Panel::Seeed, _) => {
                matches!(self.config["type"].as_str(), Some("epaper" | "epd"))
            }
            _ => false,
        }
    }
}

impl Worker {
    pub(super) fn profile(
        &mut self,
        id: &str,
        action: &str,
        data: &Value,
    ) -> Result<Response, DeliveryError> {
        let frame = playback::frame(&self.db, id)?;
        if frame.id.is_empty() {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        let mut recipe = Recipe::load(&self.db, id)?;
        let invalid = || StatusCode::UNPROCESSABLE_ENTITY.into_response();
        if action == "resend" {
            if !recipe.tokens() {
                return Ok(StatusCode::CONFLICT.into_response());
            }
            let changed=self.db.execute("INSERT INTO pfa_settings(frame_id,counter,pending) SELECT ?1,1,c.entry_id FROM pfa_playback c JOIN playlist_entry e ON e.id=c.entry_id JOIN pfa_stills p ON p.id=e.photo_id WHERE c.frame_id=?1 AND e.playlist_id=?2 ON CONFLICT(frame_id) DO UPDATE SET counter=counter+1,pending=excluded.pending",params![id,frame.playlist])?;
            return Ok(if changed == 1 {
                StatusCode::ACCEPTED
            } else {
                StatusCode::CONFLICT
            }
            .into_response());
        }
        if action == "read" {
            return Ok(
                Json(json!({"revision":recipe.revision,"settings":recipe.config})).into_response(),
            );
        }
        if !recipe.apply(data) {
            return Ok(invalid());
        }
        let Some(kind) = recipe.config["type"].as_str() else {
            return Ok(invalid());
        };
        let output = format(&frame, kind);
        let target = data["photo_id"].as_i64();
        if action == "save" {
            if data["revision"].as_i64() != Some(recipe.revision) {
                return Ok(StatusCode::CONFLICT.into_response());
            }
            let pending = if let Some(photo) = target {
                let Some(entry)=self.db.query_row("SELECT e.id FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=? AND p.id=? ORDER BY e.\"order\",e.id LIMIT 1",params![frame.playlist,photo],|r|r.get::<_,i64>(0)).optional()? else{return Ok(invalid())};
                Some(entry)
            } else {
                None
            };
            let tx = self.db.unchecked_transaction()?;
            if Recipe::load(&tx, id)?.revision != recipe.revision {
                return Ok(StatusCode::CONFLICT.into_response());
            }
            self.db.execute("INSERT INTO pfa_settings(frame_id,config,revision,pending) VALUES(?1,?2,1,?3) ON CONFLICT(frame_id) DO UPDATE SET config=excluded.config,revision=revision+1,pending=coalesce(excluded.pending,pending)",params![id,recipe.config.to_string(),pending])?;
            tx.execute(
                "INSERT INTO pfa_profiles(frame_id,revision,config) VALUES(?,?,?)",
                params![id, recipe.revision + 1, recipe.config.to_string()],
            )?;
            tx.commit()?;
            return Ok(Json(json!({"revision":recipe.revision+1})).into_response());
        }
        let Some(photo) = target else {
            return Ok(invalid());
        };
        let Some(filename) = self
            .db
            .query_row(
                "SELECT filename FROM pfa_stills WHERE id=?1",
                [photo],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        let (bytes, _) =
            self.cache
                .get(&self.uploads, Some(&filename), output, &recipe.settings)?;
        let Format::Packed(panel, landscape) = output else {
            return Ok(invalid());
        };
        let palette = recipe
            .settings
            .palette
            .as_deref()
            .map(str::parse::<Profile>)
            .transpose()?
            .unwrap_or_default();
        let mut image = panel.decode(&bytes, palette)?;
        if landscape {
            image = image::imageops::rotate90(&image);
        }
        let mut png = Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(crate::render::RenderError::Image)?;
        Ok(Response::builder()
            .header("Content-Type", "image/png")
            .header("Cache-Control", "no-store")
            .body(Body::from(png.into_inner()))?)
    }
}
