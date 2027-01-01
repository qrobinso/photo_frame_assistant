use super::{PANEL_SIZE, RenderError};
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
    fn map(&self, pixel: [u8; 3]) -> Color {
        let Some((black, white)) = self.lightness else {
            return pixel.map(f32::from);
        };
        if pixel == [0; 3] {
            return self.inks[0].map(f32::from);
        }
        if pixel == [255; 3] {
            return self.inks[1].map(f32::from);
        }
        let Lab { l, a, b, .. } = lab(pixel);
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

    pub(super) fn encode(self, image: &RgbImage, profile: Profile, dither: bool) -> Vec<u8> {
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
                    profile.map(p.0)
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
}
