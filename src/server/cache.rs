use super::DeliveryError;
use crate::render::{self, Layout, MAX_BYTES, Output, Panel, Profile, Settings};
use axum::body::Bytes;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::Read,
    path::Path,
    time::SystemTime,
};

const BUDGET: usize = 16 * 1024 * 1024;
const WELCOME: &[u8] = include_bytes!("../../static/images/frame-blank.jpg");

#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    Packed(Panel, bool),
    Lcd(u32, u32),
    Jpeg,
}

impl Format {
    pub fn output(self) -> Output {
        match self {
            Self::Packed(panel, landscape) => Output::Packed {
                panel,
                landscape,
                profile: Profile::default(),
                dither: true,
            },
            Self::Lcd(w, h) => Output::Rgb565(w, h),
            Self::Jpeg => Output::Jpeg(None),
        }
    }
}

#[derive(PartialEq)]
struct Stamp {
    name: String,
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    fn new(name: &str, meta: &fs::Metadata) -> Result<Self, DeliveryError> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return Err(DeliveryError::Source);
        }
        Ok(Self {
            name: name.to_owned(),
            length: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

#[derive(Default)]
pub struct Cache {
    disk: Option<super::disk::Disk>,
    entries: VecDeque<(Option<Stamp>, Format, Settings, Bytes)>,
    size: usize,
}

impl Cache {
    pub fn new(path: &Path) -> Self {
        Self {
            disk: super::disk::Disk::open(path)
                .map_err(|e| eprintln!("Disk cache disabled: {e}"))
                .ok(),
            ..Default::default()
        }
    }
    pub fn get(
        &mut self,
        root: &Path,
        source: Option<&str>,
        format: Format,
        settings: &Settings,
    ) -> Result<(Bytes, bool), DeliveryError> {
        // This trial uses a read-only, flat upload directory. Never follow
        // legacy filenames outside it or open special files.
        let stamp = source
            .map(|name| {
                if Path::new(name).file_name().and_then(|s| s.to_str()) != Some(name)
                    || name.contains(['\\', '\0'])
                {
                    return Err(DeliveryError::Source);
                }
                let meta = fs::symlink_metadata(root.join(name))?;
                Stamp::new(name, &meta)
            })
            .transpose()?;
        if let Some(i) = self
            .entries
            .iter()
            .position(|(s, f, opts, _)| *s == stamp && *f == format && opts == settings)
        {
            let entry = self.entries.remove(i).unwrap();
            let bytes = entry.3.clone();
            self.entries.push_front(entry);
            return Ok((bytes, true));
        }
        let mut buffer = Vec::new();
        let data = if let Some(ref key) = stamp {
            let path = root.join(&key.name);
            let mut file = File::open(&path)?;
            if Stamp::new(&key.name, &file.metadata()?)? != *key {
                return Err(DeliveryError::Source);
            }
            file.by_ref()
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut buffer)?;
            if Stamp::new(&key.name, &fs::symlink_metadata(path)?)? != *key {
                return Err(DeliveryError::Source);
            }
            buffer.as_slice()
        } else {
            WELCOME
        };
        let mask = if let Some(name) = source
            && matches!(format, Format::Packed(..))
            && (name.ends_with("_l.jpg") || name.ends_with("_p.jpg"))
        {
            let path = root.join(format!("{name}.mask.png"));
            if path.is_file() && !path.is_symlink() && path.metadata()?.len() <= MAX_BYTES as u64 {
                let bytes = fs::read(path)?;
                let decoded = render::decode(&bytes)?;
                Some(image::DynamicImage::ImageRgb8(decoded).into_luma8())
            } else {
                None
            }
        } else {
            None
        };
        let key = self
            .disk
            .as_ref()
            .map(|_| super::disk::key(data, format, settings, mask.as_ref()));
        let stored = self
            .disk
            .as_ref()
            .and_then(|disk| disk.load(key.as_deref()?));
        let hit = stored.is_some();
        let bytes = if let Some(stored) = stored {
            Bytes::from(stored)
        } else {
            let artifact = render::render_masked(
                data,
                format.output(),
                if settings.fit {
                    Layout::Fit
                } else {
                    Layout::Fill
                },
                settings,
                mask,
            )?;
            let bytes = Bytes::from(artifact.into_bytes());
            if let (Some(key), Some(disk)) = (key, &self.disk) {
                let _ = disk.save(&key, &bytes);
            }
            bytes
        };
        if bytes.len() <= BUDGET {
            while self.size + bytes.len() > BUDGET || self.entries.len() >= 128 {
                self.size -= self.entries.pop_back().unwrap().3.len();
            }
            self.size += bytes.len();
            self.entries
                .push_front((stamp, format, settings.clone(), bytes.clone()));
        }
        Ok((bytes, hit))
    }
}
