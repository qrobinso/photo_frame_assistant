use super::{Dither, PANEL_SIZE, RenderError, Settings};
use image::{Rgb, RgbImage};
use palette::{FromColor, Lab, Srgb, convert::FromColorUnclamped};
use std::str::FromStr;

type Color = [f32; 3];
const NOMINAL: [[u8; 3]; 6] = [
    [0; 3],
    [255; 3],
    [255, 255, 0],
    [255, 0, 0],
    [0, 0, 255],
    [0, 255, 0],
];

/// Spectra 6 inks as measured by the epdoptimize project (Apache-2.0, see
/// THIRD_PARTY_NOTICES.md). Key, label and swatches.
pub const PRESETS: [(&str, &str, &str); 4] = [
    (
        "spectra6",
        "Spectra 6",
        "#1F2226,#B9C7C9,#C1BB1E,#62201E,#233F8E,#35563A",
    ),
    (
        "spectra6_legacy",
        "Spectra 6, brighter",
        "#191E21,#E8E8E8,#EFDE44,#B21318,#2157BA,#125F20",
    ),
    (
        "boeber",
        "Boeber",
        "#1F2226,#D6D6D6,#DBD529,#EA4843,#416CE1,#067406",
    ),
    (
        "aitjcize",
        "aitjcize",
        "#020202,#BEC8C8,#CDCA00,#871300,#05409E,#27663C",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Waveshare,
    Seeed,
}

/// Swatches are always in black, white, yellow, red, blue, green order.
#[derive(Clone, Copy, Debug)]
pub struct Profile {
    inks: [[u8; 3]; 6],
    lightness: Option<(f32, f32)>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            inks: NOMINAL,
            lightness: None,
        }
    }
}

fn lab([r, g, b]: [u8; 3]) -> Lab {
    Lab::from_color(Srgb::new(r, g, b).into_format::<f32>())
}

impl FromStr for Profile {
    type Err = RenderError;
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let raw = PRESETS.iter().find(|p| p.0 == raw).map_or(raw, |p| p.2);
        let mut inks = [[0; 3]; 6];
        let mut parts = raw.split(',');
        for i in 0..6 {
            let hex = parts
                .next()
                .and_then(|s| s.trim().strip_prefix('#'))
                .ok_or(RenderError::Profile)?;
            if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(RenderError::Profile);
            }
            let [_, r, g, b] = u32::from_str_radix(hex, 16)
                .map_err(|_| RenderError::Profile)?
                .to_be_bytes();
            if inks[..i].contains(&[r, g, b]) {
                return Err(RenderError::Profile);
            }
            inks[i] = [r, g, b];
        }
        let (black, white) = (lab(inks[0]).l, lab(inks[1]).l);
        if parts.next().is_some() || black >= white {
            return Err(RenderError::Profile);
        }
        Ok(Self {
            inks,
            lightness: Some((black, white)),
        })
    }
}

impl Profile {
    fn map(&self, pixel: Color) -> Color {
        let Some((black, white)) = self.lightness else {
            return pixel;
        };
        if pixel == [0.; 3] {
            return self.inks[0].map(f32::from);
        }
        if pixel == [255.; 3] {
            return self.inks[1].map(f32::from);
        }
        let [r, g, b] = pixel.map(|v| v / 255.);
        let Lab { l, a, b, .. } = Lab::from_color(Srgb::new(r, g, b));
        let mapped = black + l * (white - black) / 100.;
        // Keep hue and lightness fixed, reducing chroma only for out-of-gamut colors.
        let convert = |scale: f32| {
            let rgb: Srgb = Srgb::from_color_unclamped(Lab::new(mapped, a * scale, b * scale));
            [rgb.red, rgb.green, rgb.blue]
        };
        let valid = |rgb: Color| rgb.iter().all(|v| (0.0..=1.0).contains(v));
        let mut rgb = convert(1.);
        if !valid(rgb) {
            let (mut low, mut high) = (0., 1.);
            for _ in 0..10 {
                let mid = (low + high) * 0.5;
                if valid(convert(mid)) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            rgb = convert(low);
        }
        rgb.map(|v| v * 255.)
    }
}

const GRID: usize = 49;

/// The tone mapping sampled on a colour grid, so that each pixel costs one
/// interpolation instead of a search for the reachable chroma.
struct Table(Vec<Color>);

impl Profile {
    fn table(&self) -> Table {
        let level = |i: usize| (i * 255) as f32 / (GRID - 1) as f32;
        let mut grid = Vec::with_capacity(GRID * GRID * GRID);
        for r in 0..GRID {
            for g in 0..GRID {
                for b in 0..GRID {
                    grid.push(self.map([level(r), level(g), level(b)]));
                }
            }
        }
        Table(grid)
    }
}

impl Table {
    #[inline]
    fn map(&self, pixel: [u8; 3]) -> Color {
        let split = |v: u8| {
            let at = v as usize * (GRID - 1);
            let cell = (at / 255).min(GRID - 2);
            (cell, (at - cell * 255) as f32 / 255.)
        };
        let [(r, fr), (g, fg), (b, fb)] = pixel.map(split);
        let base = (r * GRID + g) * GRID + b;
        let mut out = [0.; 3];
        for (step, weight) in [
            (0, (1. - fr) * (1. - fg)),
            (GRID, (1. - fr) * fg),
            (GRID * GRID, fr * (1. - fg)),
            (GRID * GRID + GRID, fr * fg),
        ] {
            let (near, far) = (self.0[base + step], self.0[base + step + 1]);
            for c in 0..3 {
                out[c] += weight * (near[c] * (1. - fb) + far[c] * fb);
            }
        }
        out
    }
}

/// How far a JPEG can soften a flat colour and still count as that ink.
const SOLID: i32 = 16;

fn solid_ink(pixel: [u8; 3]) -> Option<usize> {
    NOMINAL.iter().position(|ink| {
        let d = |c: usize| i32::from(pixel[c]) - i32::from(ink[c]);
        d(0) * d(0) + d(1) * d(1) + d(2) * d(2) <= SOLID * SOLID
    })
}

/// Mark strokes and hard edges, where the brightness range in a 3x3
/// neighbourhood is too large for a photographic gradient.
pub(super) fn line_art(image: &RgbImage) -> image::GrayImage {
    const CONTRAST: u8 = 100;
    let luma = image::imageops::grayscale(image);
    let (w, h) = luma.dimensions();
    let extremes = |x: u32, y: u32| {
        let (mut low, mut high) = (255, 0);
        for ny in y.saturating_sub(1)..(y + 2).min(h) {
            for nx in x.saturating_sub(1)..(x + 2).min(w) {
                let v = luma.get_pixel(nx, ny)[0];
                low = low.min(v);
                high = high.max(v);
            }
        }
        high - low
    };
    image::GrayImage::from_fn(w, h, |x, y| {
        image::Luma([if extremes(x, y) >= CONTRAST { 255 } else { 0 }])
    })
}

fn nearest(pixel: Color, swatches: &[Color; 6]) -> usize {
    let mut best = 0;
    let mut distance = f32::INFINITY;
    for (index, ink) in swatches.iter().enumerate() {
        let [r, g, b] = [pixel[0] - ink[0], pixel[1] - ink[1], pixel[2] - ink[2]];
        let d = r * r + g * g + b * b;
        if d < distance {
            best = index;
            distance = d;
        }
    }
    best
}

const CUBE: [usize; 8] = [0, 4, 5, 6, 3, 6, 2, 1];

// The nominal inks occupy six vertices of the RGB cube. Each component
// independently chooses its closer endpoint. Cyan, magenta and ties need
// the full search in palette order. Measured swatches always use that search.
#[inline]
fn nominal_ink([r, g, b]: Color) -> usize {
    let index =
        (usize::from(r > 127.5) << 2) | (usize::from(g > 127.5) << 1) | usize::from(b > 127.5);
    let ink = CUBE[index];
    if ink == 6 || r == 127.5 || g == 127.5 || b == 127.5 {
        nearest([r, g, b], &NOMINAL.map(|p| p.map(f32::from)))
    } else {
        ink
    }
}

impl Panel {
    fn codes(self) -> [u8; 6] {
        match self {
            Self::Waveshare => [0, 1, 2, 3, 5, 6],
            Self::Seeed => [15, 0, 11, 6, 13, 2],
        }
    }

    pub(super) fn encode(
        self,
        image: &RgbImage,
        profile: Profile,
        dither: bool,
        settings: &Settings,
        mask: Option<&image::GrayImage>,
    ) -> Vec<u8> {
        if mask.is_some()
            || settings.solid
            || settings.lab
            || settings.serpentine
            || settings.strength != 100
            || !matches!(settings.dither, Dither::FloydSteinberg | Dither::Nearest)
        {
            return self.advanced(image, profile, settings, mask);
        }
        let dither = dither && settings.dither != Dither::Nearest;
        if profile.lightness.is_none() {
            self.pack::<false>(image, profile, dither)
        } else {
            self.pack::<true>(image, profile, dither)
        }
    }

    fn pack<const CALIBRATED: bool>(
        self,
        image: &RgbImage,
        profile: Profile,
        dither: bool,
    ) -> Vec<u8> {
        debug_assert_eq!(image.dimensions(), PANEL_SIZE);
        let codes = self.codes();
        let swatches = profile.inks.map(|rgb| rgb.map(f32::from));
        let table = if CALIBRATED {
            profile.table()
        } else {
            Table(Vec::new())
        };
        let w = image.width() as usize;
        // One guard cell at each edge discards out-of-bounds diffusion.
        let mut current = vec![[0.; 3]; w + 2];
        let mut next = current.clone();
        let mut body = Vec::with_capacity(w * image.height() as usize / 2);
        for row in image.rows() {
            let mut high = 0;
            let mut emit = |x: usize, ink: usize| {
                if x % 2 == 0 {
                    high = codes[ink] << 4;
                } else {
                    body.push(high | codes[ink]);
                }
            };
            for (x, p) in row.enumerate() {
                // Exact, unperturbed nominal ink has no residual to diffuse.
                if !CALIBRATED && current[x + 1] == [0.; 3] {
                    let [r, g, b] = p.0;
                    let index = ((r >> 7) << 2) | ((g >> 7) << 1) | (b >> 7);
                    let ink = CUBE[index as usize];
                    if ink < NOMINAL.len() && p.0 == NOMINAL[ink] {
                        emit(x, ink);
                        continue;
                    }
                }
                let mut rgb = if CALIBRATED {
                    table.map(p.0)
                } else {
                    p.0.map(f32::from)
                };
                for (v, error) in rgb.iter_mut().zip(current[x + 1]) {
                    *v = (*v + error).clamp(0., 255.);
                }
                let ink = if CALIBRATED {
                    nearest(rgb, &swatches)
                } else {
                    nominal_ink(rgb)
                };
                emit(x, ink);
                if dither {
                    for (i, v) in rgb.into_iter().enumerate() {
                        let unit = (v - swatches[ink][i]) / 16.;
                        current[x + 2][i] += 7. * unit;
                        next[x][i] += 3. * unit;
                        next[x + 1][i] += 5. * unit;
                        next[x + 2][i] += unit;
                    }
                }
            }
            std::mem::swap(&mut current, &mut next);
            next.fill([0.; 3]);
        }
        body
    }

    pub fn decode(self, body: &[u8], profile: Profile) -> Result<RgbImage, RenderError> {
        let (w, h) = PANEL_SIZE;
        if body.len() != (w * h / 2) as usize {
            return Err(RenderError::InvalidFrame);
        }
        let mut lookup = [None; 16];
        for (code, ink) in self.codes().into_iter().zip(profile.inks) {
            lookup[code as usize] = Some(Rgb(ink));
        }
        let mut image = RgbImage::new(w, h);
        let codes = body.iter().flat_map(|b| [b >> 4, b & 15]);
        for (p, c) in image.pixels_mut().zip(codes) {
            *p = lookup[c as usize].ok_or(RenderError::InvalidFrame)?;
        }
        Ok(image)
    }
}

impl Panel {
    fn advanced(
        self,
        image: &RgbImage,
        profile: Profile,
        settings: &Settings,
        mask: Option<&image::GrayImage>,
    ) -> Vec<u8> {
        let w = image.width() as usize;
        let mut errors = vec![[0f32; 3]; 3 * (w + 4)];
        let mut body = vec![0; w * image.height() as usize / 2];
        let table = profile.lightness.map(|_| profile.table());
        let kernel = settings.dither.kernel();
        let colors = profile.inks.map(|c| c.map(f32::from));
        let convert = |[r, g, b]: Color| {
            let v: Lab = Lab::from_color(Srgb::new(r / 255., g / 255., b / 255.));
            [v.l, v.a, v.b]
        };
        let labs = colors.map(convert);
        let codes = self.codes();
        let idx = |x: i32, y: usize| y % 3 * (w + 4) + (x + 2) as usize;
        let strength = settings.strength as f32 / 100.;
        for y in 0..image.height() as usize {
            let reverse = settings.serpentine && y % 2 == 1;
            let step = if reverse { -1 } else { 1 };
            for k in 0..w {
                let x = if reverse { w - 1 - k } else { k };
                let source = image.get_pixel(x as u32, y as u32).0;
                let at = idx(x as i32, y);
                if settings.solid
                    && let Some(i) = solid_ink(source)
                {
                    errors[at] = [0.; 3];
                    body[(y * w + x) / 2] |= codes[i] << if x % 2 == 0 { 4 } else { 0 };
                    continue;
                }
                let mut rgb = match table {
                    Some(ref table) => table.map(source),
                    None => source.map(f32::from),
                };
                let protected = mask.is_some_and(|m| m.get_pixel(x as u32, y as u32)[0] > 0);
                let threshold = if settings.dither == Dither::Bayer {
                    let mut n = 0;
                    for shift in 0..3 {
                        n = n * 4 + [[0, 2], [3, 1]][(y >> shift) & 1][(x >> shift) & 1];
                    }
                    (n as f32 - 31.5) * 4. * strength
                } else {
                    0.
                };
                for (c, e) in rgb.iter_mut().zip(errors[at]) {
                    if !protected {
                        *c = (*c + e + threshold).clamp(0., 255.);
                    }
                }
                errors[at] = [0.; 3];
                let i = if settings.lab {
                    nearest(convert(rgb), &labs)
                } else {
                    nearest(rgb, &colors)
                };
                body[(y * w + x) / 2] |= codes[i] << if x % 2 == 0 { 4 } else { 0 };
                if protected {
                    continue;
                }
                let mut spread = |dx, dy, weight: f32| {
                    let slot = idx(x as i32 + dx * step, y + dy);
                    for (channel, err) in errors[slot].iter_mut().enumerate() {
                        *err += (rgb[channel] - colors[i][channel]) * weight * strength;
                    }
                };
                for &(dx, dy, weight) in kernel {
                    spread(dx, dy, weight);
                }
            }
        }
        body
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nominal_lookup_matches_exhaustive_search_including_ties() {
        let swatches = NOMINAL.map(|p| p.map(f32::from));
        let values = [
            0., 1., 30., 65.25, 90., 127., 127.5, 128., 165., 225., 254., 255.,
        ];
        for r in values {
            for g in values {
                for b in values {
                    let rgb = [r, g, b];
                    assert_eq!(nominal_ink(rgb), nearest(rgb, &swatches), "{rgb:?}");
                }
            }
        }
    }

    #[test]
    fn glyph_pixels_are_not_dithered() {
        let img = image::RgbImage::from_pixel(24, 12, image::Rgb([110; 3]));
        let mask = image::GrayImage::from_pixel(24, 12, image::Luma([255]));
        let settings = Settings {
            dither: Dither::Bayer,
            ..Default::default()
        };
        let out = Panel::Seeed.advanced(&img, Profile::default(), &settings, Some(&mask));
        assert!(out.iter().all(|v| *v == out[0]));
        let plain = Panel::Seeed.advanced(&img, Profile::default(), &settings, None);
        assert_ne!(out, plain);
    }

    #[test]
    fn presets_parse_and_the_lookup_stays_close_to_the_exact_mapping() {
        for (name, _, _) in PRESETS {
            let profile: Profile = name.parse().unwrap();
            let table = profile.table();
            let (mut worst, mut total, mut n) = (0f32, 0f32, 0f32);
            for r in (0..=255).step_by(7) {
                for g in (0..=255).step_by(7) {
                    for b in (0..=255).step_by(7) {
                        let rgb = [r as u8, g as u8, b as u8];
                        let (a, b) = (profile.map(rgb.map(f32::from)), table.map(rgb));
                        for c in 0..3 {
                            let d = (a[c] - b[c]).abs();
                            worst = worst.max(d);
                            total += d;
                            n += 1.;
                        }
                    }
                }
            }
            println!("{name} worst={worst} mean={}", total / n);
            assert!(
                worst < 8. && total / n < 0.5,
                "{name} {worst} {}",
                total / n
            );
            assert_eq!(table.map([0; 3]), profile.inks[0].map(f32::from));
            assert_eq!(table.map([255; 3]), profile.inks[1].map(f32::from));
        }
    }

    #[test]
    fn solid_ink_areas_stay_clean_beside_a_photo() {
        // Left half flat green, right half a colour no ink matches.
        let img = image::RgbImage::from_fn(64, 64, |x, _| {
            image::Rgb(if x < 32 { [0, 250, 4] } else { [190, 120, 160] })
        });
        let profile: Profile = "spectra6".parse().unwrap();
        for dither in [
            Dither::FloydSteinberg,
            Dither::Atkinson,
            Dither::Jarvis,
            Dither::Stucki,
            Dither::Bayer,
        ] {
            let settings = Settings {
                dither,
                solid: true,
                ..Default::default()
            };
            let out = Panel::Waveshare.encode(&img, profile, true, &settings, None);
            for row in out.chunks(32) {
                assert!(row[..16].iter().all(|v| *v == 0x66), "{dither:?}");
            }
            let inks: std::collections::HashSet<_> =
                out.chunks(32).flat_map(|r| &r[16..]).collect();
            assert!(inks.len() > 1, "{dither:?}");
        }
    }

    #[test]
    fn line_art_keeps_hard_edges_undithered() {
        let img = image::RgbImage::from_fn(64, 64, |x, _| {
            image::Rgb(if (30..32).contains(&x) {
                [20; 3]
            } else {
                [235; 3]
            })
        });
        let mask = line_art(&img);
        for y in 0..64 {
            assert!((29..33).all(|x| mask.get_pixel(x, y)[0] == 255));
            assert_eq!(mask.get_pixel(10, y)[0], 0);
        }
    }
}
