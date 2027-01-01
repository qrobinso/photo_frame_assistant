//! Render without database, network or filesystem dependencies.
mod ink;
pub use ink::{Panel, Profile};

use fast_image_resize::{
    PixelType, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use image::{
    DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops,
};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use thiserror::Error;

pub const RENDERER_VERSION: u32 = 2;
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_PIXELS: u64 = 48_000_000;
const PANEL_SIZE: (u32, u32) = (1200, 1600);

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("input exceeds 10 MiB")]
    TooLarge,
    #[error("invalid or excessive dimensions (maximum 48 MP, 16384 per side)")]
    Dimensions,
    #[error("expected six distinct #RRGGBB swatches, black darker than white")]
    Profile,
    #[error("invalid frame length or ink code")]
    InvalidFrame,
    #[error(transparent)]
    Image(#[from] image::ImageError),
    #[error(transparent)]
    Resize(#[from] fast_image_resize::ResizeError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy)]
pub enum Output {
    Packed {
        panel: Panel,
        landscape: bool,
        profile: Profile,
        dither: bool,
    },
    Rgb565(u32, u32),
    Jpeg(Option<(u32, u32)>),
}

#[derive(Clone, Copy)]
pub enum Layout {
    Fill,
    Fit,
}

pub struct Artifact {
    body: Vec<u8>,
    output: Output,
    size: (u32, u32),
    hash: [u8; 32],
}

impl Artifact {
    pub fn bytes(&self) -> &[u8] {
        &self.body
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.body
    }
    pub fn body_hash(&self) -> &[u8; 32] {
        &self.hash
    }

    /// Candidate for explicitly opted-in ESP32s only. Other clients keep numeric IDs.
    pub fn refresh_token(&self, counter: u64) -> Option<String> {
        let Output::Packed { panel, .. } = self.output else {
            return None;
        };
        let format = match panel {
            Panel::Waveshare => 1,
            Panel::Seeed => 2,
        };
        let digest = Sha256::new()
            .chain_update(b"pfa2")
            .chain_update([format])
            .chain_update(self.hash)
            .chain_update(counter.to_be_bytes())
            .finalize();
        let prefix = u128::from_be_bytes(digest[..16].try_into().unwrap()) >> 32;
        Some(format!("r2-{prefix:024x}"))
    }

    /// Decode the actual wire payload, then return to the viewer's orientation.
    pub fn preview(&self) -> Result<RgbImage, RenderError> {
        let (w, h) = self.size;
        Ok(match self.output {
            Output::Packed {
                panel,
                landscape,
                profile,
                ..
            } => {
                let image = panel.decode(&self.body, profile)?;
                if landscape {
                    imageops::rotate90(&image)
                } else {
                    image
                }
            }
            Output::Jpeg(_) => image::load_from_memory(&self.body)?.into_rgb8(),
            Output::Rgb565(..) => {
                let mut img = RgbImage::new(w, h);
                for (pixel, word) in img.pixels_mut().zip(self.body.as_chunks::<2>().0) {
                    let bits = u16::from_be_bytes(*word);
                    let (r, g, b) = (
                        (bits >> 11) as u8,
                        ((bits >> 5) & 63) as u8,
                        (bits & 31) as u8,
                    );
                    *pixel = Rgb([r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]);
                }
                img
            }
        })
    }
}

fn check_size((w, h): (u32, u32)) -> Result<(), RenderError> {
    if w == 0 || h == 0 || w.max(h) > 16384 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(RenderError::Dimensions);
    }
    Ok(())
}

fn decode(data: &[u8]) -> Result<RgbImage, RenderError> {
    if data.len() > MAX_BYTES {
        return Err(RenderError::TooLarge);
    }
    let reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    check_size(decoder.dimensions())?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    if !image.color().has_alpha() {
        return Ok(image.into_rgb8());
    }
    // Composite transparency over white before resampling.
    let rgba = image.into_rgba8();
    Ok(RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        Rgb([r, g, b].map(|v| 255 - (((255 - v) as u16 * a as u16 + 127) / 255) as u8))
    }))
}

fn compose(image: RgbImage, (w, h): (u32, u32), layout: Layout) -> Result<RgbImage, RenderError> {
    let (iw, ih) = image.dimensions();
    if (iw, ih) == (w, h) {
        return Ok(image);
    }
    // Crop in the resampler so a full-resolution crop never has to be copied.
    let input = ImageRef::new(iw, ih, image.as_raw(), PixelType::U8x3)
        .map_err(|_| RenderError::Dimensions)?;
    let resize = |x, y, options: ResizeOptions| {
        check_size((iw, y))?;
        check_size((x, ih))?;
        let mut output = Image::new(x, y, PixelType::U8x3);
        Resizer::new().resize(&input, &mut output, &options)?;
        RgbImage::from_raw(x, y, output.into_vec()).ok_or(RenderError::Dimensions)
    };
    let wide = iw * h > ih * w;
    match layout {
        Layout::Fill => {
            // Crop first so panoramas never require a huge stretched canvas.
            let (cw, ch) = if wide {
                ((ih * w / h).max(1), ih)
            } else {
                (iw, (iw * h / w).max(1))
            };
            let options = ResizeOptions::new().crop(
                ((iw - cw) / 2).into(),
                ((ih - ch) / 2).into(),
                cw.into(),
                ch.into(),
            );
            resize(w, h, options)
        }
        Layout::Fit => {
            let (fw, fh) = if wide {
                (w, (ih * w / iw).max(1))
            } else {
                ((iw * h / ih).max(1), h)
            };
            let scaled = resize(fw, fh, ResizeOptions::new())?;
            let mut canvas = RgbImage::new(w, h);
            imageops::replace(
                &mut canvas,
                &scaled,
                ((w - fw) / 2).into(),
                ((h - fh) / 2).into(),
            );
            Ok(canvas)
        }
    }
}

pub fn render(data: &[u8], output: Output, layout: Layout) -> Result<Artifact, RenderError> {
    let source = decode(data)?;
    let size = match output {
        Output::Packed {
            landscape: true, ..
        } => (PANEL_SIZE.1, PANEL_SIZE.0),
        Output::Packed { .. } => PANEL_SIZE,
        Output::Rgb565(w, h) => (w, h),
        Output::Jpeg(size) => size.unwrap_or(source.dimensions()),
    };
    check_size(size)?;
    let image = compose(source, size, layout)?;
    let body = match output {
        Output::Packed {
            panel,
            landscape,
            profile,
            dither,
        } => {
            let native = if landscape {
                imageops::rotate270(&image)
            } else {
                image
            };
            panel.encode(&native, profile, dither)
        }
        Output::Rgb565(..) => image
            .pixels()
            .flat_map(|p| {
                let [r, g, b] = p.0.map(u16::from);
                ((r & 248) << 8 | (g & 252) << 3 | b >> 3).to_be_bytes()
            })
            .collect(),
        Output::Jpeg(_) => {
            let mut buf = Vec::new();
            JpegEncoder::new_with_quality(&mut buf, 90).encode_image(&image)?;
            buf
        }
    };
    Ok(Artifact {
        hash: Sha256::digest(&body).into(),
        body,
        output,
        size,
    })
}
