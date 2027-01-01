use super::DeliveryError;
use crate::render::{self, Layout, MAX_BYTES, Output, Panel, Profile};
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
    fn output(self) -> Output {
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
    entries: VecDeque<(Option<Stamp>, Format, Bytes)>,
    size: usize,
}

impl Cache {
    pub fn get(
        &mut self,
        root: &Path,
        source: Option<&str>,
        format: Format,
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
            .position(|(s, f, _)| *s == stamp && *f == format)
        {
            let entry = self.entries.remove(i).unwrap();
            let bytes = entry.2.clone();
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
        let artifact = render::render(data, format.output(), Layout::Fill)?;
        let bytes = Bytes::from(artifact.into_bytes());
        if bytes.len() <= BUDGET {
            while self.size + bytes.len() > BUDGET || self.entries.len() >= 128 {
                self.size -= self.entries.pop_back().unwrap().2.len();
            }
            self.size += bytes.len();
            self.entries.push_front((stamp, format, bytes.clone()));
        }
        Ok((bytes, false))
    }
}
