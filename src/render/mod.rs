//! Render without database, network or filesystem dependencies.
mod color;
#[cfg(feature = "tract-onnx")]
mod faces;
mod ink;
mod options;
pub use ink::{PRESETS, Panel, Profile};
pub use options::{Dither, Settings};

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

pub const RENDERER_VERSION: u32 = 4;
/// The largest upload limit that 0.5 offered.
pub const MAX_MIB: usize = 50;
pub const MAX_BYTES: usize = MAX_MIB * 1024 * 1024;
// "48 MP" phones save 8064x6048 and "50 MP" ones 8160x6120.
const MAX_PIXELS: u64 = 51_000_000;
const PANEL_SIZE: (u32, u32) = (1200, 1600);

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid or unsupported source color profile")]
    Color,
    #[error("unsupported HEIF or AVIF container")]
    Container,
    #[error("input exceeds 50 MiB")]
    TooLarge,
    #[error("invalid or excessive dimensions (maximum 51 MP, 16384 per side)")]
    Dimensions,
    #[error("expected six distinct #RRGGBB swatches, black darker than white")]
    Profile,
    #[error("image setting out of range")]
    Settings,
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
        Some(token(panel, self.hash, counter))
    }
}
pub fn token(panel: Panel, hash: [u8; 32], counter: u64) -> String {
    let format = match panel {
        Panel::Waveshare => 1,
        Panel::Seeed => 2,
    };
    let digest = Sha256::new()
        .chain_update(b"pfa2")
        .chain_update([format])
        .chain_update(hash)
        .chain_update(counter.to_be_bytes())
        .finalize();
    let prefix = u128::from_be_bytes(digest[..16].try_into().unwrap()) >> 32;
    format!("r2-{prefix:024x}")
}

impl Artifact {
    /// Decode the actual wire payload, then return to the viewer's orientation.
    pub fn preview(&self) -> Result<RgbImage, RenderError> {
        let inks = match self.output {
            Output::Packed { profile, .. } => profile,
            _ => Profile::default(),
        };
        self.preview_in(inks)
    }
    /// Show an e-paper body in the given ink colours, whatever it was dithered for.
    pub fn preview_in(&self, inks: Profile) -> Result<RgbImage, RenderError> {
        let (w, h) = self.size;
        Ok(match self.output {
            Output::Packed {
                panel, landscape, ..
            } => {
                let image = panel.decode(&self.body, inks)?;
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

pub(crate) fn decode(data: &[u8]) -> Result<RgbImage, RenderError> {
    if data.len() > MAX_BYTES {
        return Err(RenderError::TooLarge);
    }
    #[cfg(feature = "libheif-rs")]
    if data.get(4..8) == Some(b"ftyp")
        && matches!(data.get(8..12), Some(b"heic" | b"heix" | b"mif1" | b"avif"))
    {
        return color::heif(data);
    }
    let reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    check_size(decoder.dimensions())?;
    let icc = decoder
        .icc_profile()?
        .as_deref()
        .map(color::profile)
        .transpose()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    color::normalize(image, icc)
}

pub(crate) fn compose(
    image: RgbImage,
    (w, h): (u32, u32),
    layout: Layout,
) -> Result<RgbImage, RenderError> {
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
            #[cfg(feature = "tract-onnx")]
            let (x, y) = faces::crop(&image, cw, ch);
            #[cfg(not(feature = "tract-onnx"))]
            let (x, y) = ((iw - cw) / 2, (ih - ch) / 2);
            let options = ResizeOptions::new().crop(x.into(), y.into(), cw.into(), ch.into());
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
    render_with(data, output, layout, &Settings::default())
}
pub fn render_with(
    data: &[u8],
    output: Output,
    layout: Layout,
    settings: &Settings,
) -> Result<Artifact, RenderError> {
    render_masked(data, output, layout, settings, None)
}
pub(crate) fn render_masked(
    data: &[u8],
    mut output: Output,
    layout: Layout,
    settings: &Settings,
    mask: Option<image::GrayImage>,
) -> Result<Artifact, RenderError> {
    settings.validate()?;
    if let Output::Packed {
        ref mut profile, ..
    } = output
        && let Some(ref p) = settings.palette
    {
        *profile = p.parse()?;
    }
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
    let image = settings.layout(source, size, layout)?;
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
            let mask = mask.map(|m| {
                let pad = settings.padding.min((size.0.min(size.1) - 1) / 2);
                let mut canvas = image::GrayImage::new(size.0, size.1);
                let scaled = imageops::resize(
                    &m,
                    size.0 - 2 * pad,
                    size.1 - 2 * pad,
                    imageops::FilterType::Nearest,
                );
                imageops::replace(&mut canvas, &scaled, pad.into(), pad.into());
                if landscape {
                    imageops::rotate270(&canvas)
                } else {
                    canvas
                }
            });
            let mask = match (settings.line_art, mask) {
                (true, None) => Some(ink::line_art(&native)),
                (true, Some(mut glyphs)) => {
                    for (g, edge) in glyphs.iter_mut().zip(ink::line_art(&native).iter()) {
                        *g |= edge;
                    }
                    Some(glyphs)
                }
                (false, mask) => mask,
            };
            panel.encode(&native, profile, dither, settings, mask.as_ref())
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

#[cfg(feature = "libheif-rs")]
#[test]
fn decodes_heif() {
    assert!(decode(include_bytes!("fixture.heic")).is_ok());
}
