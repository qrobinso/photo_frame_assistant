use super::*;
use crate::render;
use base64::Engine;
use image::{RgbImage, imageops};
use std::{fs, io::Write};
const UNSUPPORTED: Failure = Failure::Input(415, "Unsupported or invalid still image");

pub fn read(root: &Path, file: &str) -> Result<Vec<u8>> {
    if file.contains(['/', '\\', '\0']) || file.starts_with('.') || file.is_empty() {
        return Err(MISSING);
    }
    let path = root.join(file);
    let stat = fs::symlink_metadata(&path).map_err(|_| MISSING)?;
    if !stat.is_file() || stat.len() > render::MAX_BYTES as u64 {
        return Err(MISSING);
    }
    Ok(fs::read(path)?)
}
pub fn save(root: &Path, file: &str, bytes: &[u8]) -> Result<()> {
    if bytes.len() > render::MAX_BYTES {
        return Err(Failure::Input(413, "Image too large"));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(root.join(file))
        .map_err(|e| e.error)?;
    Ok(())
}
fn jpeg(img: &RgbImage) -> Result<Vec<u8>> {
    let mut b = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut b, 95).encode_image(img)?;
    Ok(b)
}
fn edit(mut img: RgbImage, d: &Value) -> Result<RgbImage> {
    let factor = |k: &str| -> Result<f32> {
        if d.get(k).is_none() {
            return Ok(1.);
        }
        d[k].as_f64()
            .or_else(|| d[k].as_str()?.parse().ok())
            .filter(|v| (0.0..=5.).contains(v))
            .map(|n| n as f32)
            .ok_or(INVALID)
    };
    let (brightness, contrast, saturation, sharp) = (
        factor("brightness")?,
        factor("contrast")?,
        factor("saturation")?,
        factor("sharpness")?,
    );
    for px in img.pixels_mut() {
        let c =
            px.0.map(|x| (f32::from(x) * brightness - 127.5) * contrast + 127.5);
        let gray = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        px.0 = c.map(|x| (gray + (x - gray) * saturation).round() as u8);
    }
    if sharp != 1. {
        let blurred = imageops::blur(&img, 1.);
        for (p, b) in img.pixels_mut().zip(blurred.pixels()) {
            for i in 0..3 {
                p[i] =
                    (f32::from(b[i]) + (f32::from(p[i]) - f32::from(b[i])) * sharp).round() as u8;
            }
        }
    }
    Ok(match d["rotation"].as_i64().unwrap_or(0).rem_euclid(360) {
        0 => img,
        90 => imageops::rotate270(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate90(&img),
        _ => return Err(INVALID),
    })
}
pub struct Files {
    pub original: String,
    pub thumbnail: String,
    pub portrait: Option<String>,
    pub landscape: Option<String>,
}
pub fn publish(
    root: &Path,
    bytes: &[u8],
    edits: Option<&Value>,
    wide: Option<&[u8]>,
) -> Result<Files> {
    let mut img = render::decode(bytes).map_err(|_| UNSUPPORTED)?;
    let ext = match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Gif) => "gif",
        Ok(image::ImageFormat::Jpeg) => "jpg",
        _ => "heic",
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let original = if let Some(d) = edits {
        img = edit(img, d)?;
        format!("{id}.jpg")
    } else {
        format!("{id}.{ext}")
    };
    let portrait = format!("{id}_p.jpg");
    let landscape = format!("{id}_l.jpg");
    let thumbnail = format!("{id}_thumb.jpg");
    let thumbs = root.join("thumbnails");
    fs::create_dir_all(&thumbs)?;
    if fs::symlink_metadata(&thumbs)?.is_symlink() {
        return Err(INVALID);
    }
    let scale = 320.0 / img.width().max(img.height()) as f64;
    let thumb = imageops::thumbnail(
        &img,
        ((img.width() as f64 * scale) as u32).max(1),
        ((img.height() as f64 * scale) as u32).max(1),
    );
    save(&thumbs, &thumbnail, &jpeg(&thumb)?)?;
    if edits.is_some() {
        save(root, &original, &jpeg(&img)?)?;
    } else {
        save(root, &original, bytes)?;
    }
    if let Some(other) = wide {
        save(root, &portrait, bytes)?;
        save(root, &landscape, other)?;
    }
    Ok(Files {
        original,
        thumbnail,
        portrait: wide.map(|_| portrait),
        landscape: wide.map(|_| landscape),
    })
}
pub fn delete(db: &Connection, photo: i64) -> Result<()> {
    let lists = rows(
        db,
        "SELECT DISTINCT playlist_id FROM playlist_entry WHERE photo_id=?",
        [photo],
    )?;
    db.execute(
        "UPDATE photo_frame SET current_photo_id=NULL WHERE current_photo_id=?",
        [photo],
    )?;
    db.execute("DELETE FROM playlist_entry WHERE photo_id=?", [photo])?;
    for l in lists {
        if let Some(p) = l["playlist_id"].as_i64() {
            albums::invalidate(db, p)?;
        }
    }
    db.execute("DELETE FROM photo WHERE id=?", [photo])?;
    Ok(())
}
fn media(w: &Worker, file: &str, thumbnail: bool) -> Result<Response> {
    let root = if thumbnail {
        one(
            &w.db,
            "SELECT id FROM pfa_stills WHERE thumbnail=? LIMIT 1",
            [file],
        )?;
        let dir = w.uploads.join("thumbnails");
        if dir.is_symlink() {
            return Err(MISSING);
        }
        dir
    } else {
        one(
            &w.db,
            "SELECT id FROM pfa_stills WHERE ?1 IN(filename,portrait_version,landscape_version) LIMIT 1",
            [file],
        )?;
        w.uploads.clone()
    };
    let mut bytes = read(&root, file)?;
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => "image/png",
        Ok(image::ImageFormat::Gif) => "image/gif",
        Ok(image::ImageFormat::Jpeg) => "image/jpeg",
        _ => {
            bytes = jpeg(&render::decode(&bytes).map_err(|_| UNSUPPORTED)?)?;
            "image/jpeg"
        }
    };
    Ok((
        [
            ("content-type", mime),
            ("x-content-type-options", "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
pub fn handle(
    w: &Worker,
    m: &str,
    path: &[&str],
    d: &Value,
    file: Option<&[u8]>,
) -> Result<Response> {
    let db = &w.db;
    match (m, path) {
        ("GET", ["api", "photos"]) => {
            return Ok(ok(json!(rows(
                db,
                "SELECT id,filename,thumbnail FROM pfa_stills ORDER BY uploaded_at DESC,id DESC",
                []
            )?)));
        }
        ("GET", ["photos", f]) => return media(w, f, false),
        ("GET", ["photos", "thumbnails", f]) => return media(w, f, true),
        ("POST", ["api", "playlist", "add"]) => {
            let tx = db.unchecked_transaction()?;
            albums::queue(db, name(&d["frame_id"])?, id(&d["photo_id"])?)?;
            tx.commit()?;
            return Ok(success());
        }
        ("POST", ["upload"] | ["api", "gallery", "add"]) => {
            let decoded;
            let bytes = if path.len() == 1 {
                file.ok_or(INVALID)?
            } else {
                let img = d["image"].as_str().ok_or(INVALID)?;
                decoded = base64::engine::general_purpose::STANDARD
                    .decode(img.rsplit(',').next().unwrap_or(""))
                    .map_err(|_| UNSUPPORTED)?;
                &decoded
            };
            if bytes.len()
                > system::settings()["max_upload_size"].as_u64().unwrap_or(10) as usize
                    * 1024
                    * 1024
            {
                return Err(Failure::Input(413, "Image too large"));
            }
            let f = publish(&w.uploads, bytes, None, None)?;
            let tx = db.unchecked_transaction()?;
            db.execute("INSERT INTO photo(filename,thumbnail,portrait_version,landscape_version,uploaded_at,heading,media_type,source) VALUES(?,?,?,?,datetime('now'),?,'photo','upload')",params![f.original,f.thumbnail,f.portrait,f.landscape,d["heading"].as_str().unwrap_or("")])?;
            let photo = db.last_insert_rowid();
            if let Ok(p) = id(&d["playlist_id"]) {
                let _ = albums::add(db, p, &[photo], false, false)?;
            } else if let Ok(frame) = name(&d["frame_id"]) {
                albums::queue(db, frame, photo)?;
            }
            tx.commit()?;
            return Ok(ok(
                json!({"success":true,"photo_id":photo,"filename":f.original}),
            ));
        }
        _ => (),
    }
    let raw = match (m, path) {
        ("GET" | "DELETE", ["api", "photos", id])
        | ("DELETE", ["photos", id, "delete"])
        | ("POST", ["api", "photos", id, "regenerate"] | ["photos", id, "edit"]) => id,
        _ => return Err(MISSING),
    };
    let photo: i64 = raw.parse().map_err(|_| MISSING)?;
    let row = one(db, "SELECT * FROM pfa_stills WHERE id=?", [photo])?;
    if m == "GET" {
        return Ok(ok(row));
    }
    if db
        .prepare_cached("SELECT 1 FROM plugin_instance WHERE photo_id=?")?
        .exists([photo])?
    {
        return Err(Failure::Input(400, "Managed by a plugin"));
    }
    if m == "DELETE" {
        let tx = db.unchecked_transaction()?;
        delete(db, photo)?;
        tx.commit()?;
        return Ok(success());
    }
    let old = name(&row["filename"])?;
    let bytes = read(&w.uploads, old)?;
    let edits = path.last() == Some(&"edit")
        && [
            "brightness",
            "saturation",
            "contrast",
            "rotation",
            "sharpness",
        ]
        .iter()
        .any(|k| d.get(k).is_some());
    let f = publish(&w.uploads, &bytes, edits.then_some(d), None)?;
    let mut meta: Value = row["exif_metadata"]
        .as_str()
        .and_then(|x| serde_json::from_str(x).ok())
        .filter(Value::is_object)
        .unwrap_or(json!({}));
    if let Some(date) = d.get("dateTime") {
        for key in ["DateTime", "DateTimeOriginal", "DateTimeDigitized"] {
            meta[key] = date.clone();
        }
    }
    db.execute("UPDATE photo SET filename=?,thumbnail=?,portrait_version=?,landscape_version=?,heading=coalesce(?,heading),exif_metadata=? WHERE id=?",params![if edits{&f.original}else{old},f.thumbnail,f.portrait,f.landscape,d["heading"].as_str(),meta.to_string(),photo])?;
    Ok(ok(
        json!({"success":true,"photo_id":photo,"thumbnail":f.thumbnail,"portrait_version":f.portrait,"landscape_version":f.landscape}),
    ))
}
