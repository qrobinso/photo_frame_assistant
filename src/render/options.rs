use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dither {
    #[default]
    FloydSteinberg,
    Nearest,
    Atkinson,
    Jarvis,
    Stucki,
    Bayer,
}

impl Dither {
    /// Share of the error each later pixel receives, as (right, down, weight).
    pub(super) fn kernel(self) -> &'static [(i32, usize, f32)] {
        const A: f32 = 1. / 8.;
        const F: f32 = 1. / 16.;
        const J: f32 = 1. / 48.;
        const S: f32 = 1. / 42.;
        match self {
            Self::FloydSteinberg => &[(1, 0, 7. * F), (-1, 1, 3. * F), (0, 1, 5. * F), (1, 1, F)],
            Self::Atkinson => &[
                (1, 0, A),
                (2, 0, A),
                (-1, 1, A),
                (0, 1, A),
                (1, 1, A),
                (0, 2, A),
            ],
            Self::Jarvis => &[
                (1, 0, 7. * J),
                (2, 0, 5. * J),
                (-2, 1, 3. * J),
                (-1, 1, 5. * J),
                (0, 1, 7. * J),
                (1, 1, 5. * J),
                (2, 1, 3. * J),
                (-2, 2, J),
                (-1, 2, 3. * J),
                (0, 2, 5. * J),
                (1, 2, 3. * J),
                (2, 2, J),
            ],
            Self::Stucki => &[
                (1, 0, 8. * S),
                (2, 0, 4. * S),
                (-2, 1, 2. * S),
                (-1, 1, 4. * S),
                (0, 1, 8. * S),
                (1, 1, 4. * S),
                (2, 1, 2. * S),
                (-2, 2, S),
                (-1, 2, 2. * S),
                (0, 2, 4. * S),
                (1, 2, 2. * S),
                (2, 2, S),
            ],
            Self::Nearest | Self::Bayer => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub palette: Option<String>,
    pub fit: bool,
    pub contrast_factor: f32,
    pub saturation: f32,
    pub blue_adjustment: f32,
    pub padding: u32,
    pub overshoot_guard_enabled: bool,
    pub dither: Dither,
    pub strength: u8,
    pub serpentine: bool,
    pub lab: bool,
    /// Brightness in fiftieths of a stop.
    pub exposure: i32,
    /// Midtone contrast, -100 to 100.
    pub s_curve: i32,
    /// Keep flat areas that already match an ink free of dither.
    pub solid: bool,
    /// Keep strokes and hard edges free of dither.
    pub line_art: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            palette: None,
            fit: false,
            contrast_factor: 1.,
            saturation: 100.,
            blue_adjustment: 0.,
            padding: 0,
            overshoot_guard_enabled: true,
            dither: Dither::default(),
            strength: 100,
            serpentine: false,
            lab: false,
            exposure: 0,
            s_curve: 0,
            solid: false,
            line_art: false,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), RenderError> {
        if !(0.5..=2.).contains(&self.contrast_factor)
            || !(0.0..=300.).contains(&self.saturation)
            || !(0.0..=20.).contains(&self.blue_adjustment)
            || self.padding > 500
            || self.strength > 100
            || !(-100..=100).contains(&self.exposure)
            || !(-100..=100).contains(&self.s_curve)
        {
            return Err(RenderError::Settings);
        }
        if let Some(ref p) = self.palette {
            p.parse::<Profile>()?;
        }
        Ok(())
    }
    fn tone(&self, img: &mut RgbImage) {
        if self.exposure == 0 && self.s_curve == 0 {
            return;
        }
        let gain = (self.exposure as f32 / 50.).exp2();
        let amount = self.s_curve as f32 / 100.;
        let curve: [u8; 256] = std::array::from_fn(|i| {
            let v = i as f32 / 255.;
            let linear = if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            };
            let lit = (linear * gain).min(1.);
            let v = if lit <= 0.0031308 {
                lit * 12.92
            } else {
                1.055 * lit.powf(1. / 2.4) - 0.055
            };
            // Blend toward, or away from, a smoothstep pinned at both ends.
            let v = v + amount * (v * v * (3. - 2. * v) - v);
            (v * 255.).round() as u8
        });
        for v in img.iter_mut() {
            *v = curve[*v as usize];
        }
    }
    fn adjust(&self, img: &mut RgbImage) {
        self.tone(img);
        if self.blue_adjustment != 0. {
            imageops::colorops::huerotate_in_place(
                img,
                (-1.8 * self.blue_adjustment).round() as i32,
            );
        }
        if self.contrast_factor == 1. && self.saturation == 100. {
            return;
        }
        let change = |rgb: [u8; 3], amount: f32| {
            let [r, g, b] = rgb.map(f32::from);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let boost = |v: f32| if v > 1. { 1. + amount * (v - 1.) } else { v };
            rgb.map(|v| {
                ((v as f32 - y) * boost(self.saturation / 100.) + y - 127.5)
                    * boost(self.contrast_factor)
                    + 127.5
            })
        };
        let clipped = || {
            img.pixels()
                .filter(|p| change(p.0, 1.).iter().any(|v| *v < -0.01 || *v > 255.01))
                .count()
        };
        let amount = if self.overshoot_guard_enabled
            && (self.contrast_factor > 1. || self.saturation > 100.)
            && clipped() > img.width() as usize * img.height() as usize / 20
        {
            0.5
        } else {
            1.
        };
        for p in img.pixels_mut() {
            p.0 = change(p.0, amount).map(|v| v.round() as u8);
        }
    }
    pub(super) fn layout(
        &self,
        source: RgbImage,
        (w, h): (u32, u32),
        layout: Layout,
    ) -> Result<RgbImage, RenderError> {
        let pad = self.padding.min((w.min(h) - 1) / 2);
        let mut img = compose(source, (w - pad * 2, h - pad * 2), layout)?;
        self.adjust(&mut img);
        if pad == 0 {
            return Ok(img);
        }
        let mut canvas = RgbImage::new(w, h);
        imageops::replace(&mut canvas, &img, pad.into(), pad.into());
        Ok(canvas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposure_and_curve_keep_black_and_white_and_move_the_middle() {
        let tone = |exposure, s_curve, v: u8| {
            let mut img = RgbImage::from_pixel(1, 1, Rgb([v; 3]));
            let settings = Settings {
                exposure,
                s_curve,
                ..Default::default()
            };
            settings.adjust(&mut img);
            img.get_pixel(0, 0)[0]
        };
        assert_eq!(tone(0, 0, 77), 77);
        for (e, s) in [(50, 0), (0, 100), (0, -100)] {
            assert_eq!((tone(e, s, 0), tone(e, s, 255)), (0, 255));
        }
        assert!(tone(50, 0, 100) > 100 && tone(-50, 0, 100) < 100);
        assert!(tone(0, 60, 64) < 64 && tone(0, 60, 192) > 192);
        assert!(tone(0, -60, 64) > 64 && tone(0, -60, 192) < 192);
    }

    #[test]
    fn a_48_megapixel_phone_photo_is_accepted() {
        assert!(check_size((8064, 6048)).is_ok());
        assert!(check_size((12000, 9000)).is_err());
    }
}
