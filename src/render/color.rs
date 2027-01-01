use super::{RenderError, RgbImage};
use image::DynamicImage;
use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, TransformOptions};

pub fn profile(bytes: &[u8]) -> Result<ColorProfile, RenderError> {
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(RenderError::Color);
    }
    ColorProfile::new_from_slice(bytes).map_err(|_| RenderError::Color)
}

pub fn normalize(
    image: DynamicImage,
    profile: Option<ColorProfile>,
) -> Result<RgbImage, RenderError> {
    let (w, h) = (image.width(), image.height());
    let alpha = image.color().has_alpha();
    if !alpha && profile.is_none() {
        return Ok(image.into_rgb8());
    }
    let mut rgba = image.into_rgba8();
    if let Some(profile) = profile {
        let layout = match profile.color_space {
            DataColorSpace::Rgb => Layout::Rgba,
            DataColorSpace::Gray => Layout::GrayAlpha,
            _ => return Err(RenderError::Color),
        };
        let transform = profile
            .create_transform_8bit(
                layout,
                &ColorProfile::new_srgb(),
                Layout::Rgba,
                TransformOptions {
                    rendering_intent: RenderingIntent::RelativeColorimetric,
                    prefer_fixed_point: false,
                    ..Default::default()
                },
            )
            .map_err(|_| RenderError::Color)?;
        let mut line = vec![0; w as usize * 4];
        for row in rgba.chunks_exact_mut(w as usize * 4) {
            if layout == Layout::GrayAlpha {
                for (p, luma) in row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(line.as_chunks_mut::<2>().0.iter_mut())
                {
                    luma.copy_from_slice(&[p[0], p[3]]);
                }
            } else {
                line.copy_from_slice(row);
            }
            transform
                .transform(
                    &line[..if layout == Layout::GrayAlpha {
                        row.len() / 2
                    } else {
                        row.len()
                    }],
                    row,
                )
                .map_err(|_| RenderError::Color)?;
        }
    }
    if !alpha {
        return Ok(DynamicImage::ImageRgba8(rgba).into_rgb8());
    }
    // Alpha is coverage. Blend linear light, never encoded sRGB channel values.
    let linear: [f32; 256] = std::array::from_fn(|v| {
        palette::Srgb::new(v as u8, 0, 0)
            .into_format::<f32>()
            .into_linear()
            .red
    });
    Ok(RgbImage::from_fn(w, h, |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        if a == 255 {
            return image::Rgb([r, g, b]);
        }
        let [r, g, b] = [r, g, b].map(|v| 1. - (1. - linear[v as usize]) * (a as f32 / 255.));
        let c =
            palette::Srgb::<f32>::from_linear(palette::LinSrgb::new(r, g, b)).into_format::<u8>();
        image::Rgb([c.red, c.green, c.blue])
    }))
}

#[cfg(feature = "libheif-rs")]
pub fn heif(data: &[u8]) -> Result<RgbImage, RenderError> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let lib = LibHeif::new();
    let ctx = HeifContext::read_from_bytes(data).map_err(|_| RenderError::Container)?;
    let handle = ctx
        .primary_image_handle()
        .map_err(|_| RenderError::Container)?;
    super::check_size((handle.width(), handle.height()))?;
    let source = if let Some(icc) = handle.color_profile_raw() {
        Some(profile(&icc.data)?)
    } else if let Some(tags) = handle.color_profile_nclx() {
        match (
            tags.color_primaries() as u32,
            tags.transfer_characteristics() as u32,
        ) {
            (_, 16 | 18) => return Err(RenderError::Color),
            (12, 13 | 2) => Some(ColorProfile::new_display_p3()),
            (9, 14 | 15) => Some(ColorProfile::new_bt2020()),
            (1 | 2, 1 | 2 | 13) => None,
            _ => return Err(RenderError::Color),
        }
    } else {
        None
    };
    let decoded = lib
        .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgba), None)
        .map_err(|_| RenderError::Container)?;
    let plane = decoded.planes().interleaved.ok_or(RenderError::Container)?;
    super::check_size((plane.width, plane.height))?;
    let mut rgba = image::RgbaImage::new(plane.width, plane.height);
    for (input, output) in plane
        .data
        .chunks_exact(plane.stride)
        .zip(rgba.chunks_exact_mut(plane.width as usize * 4))
    {
        output.copy_from_slice(&input[..output.len()]);
    }
    normalize(DynamicImage::ImageRgba8(rgba), source)
}
