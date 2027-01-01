use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dither {
    #[default]
    FloydSteinberg,
    Nearest,
    Atkinson,
    Bayer,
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
        {
            return Err(RenderError::Dimensions);
        }
        if let Some(ref p) = self.palette {
            p.parse::<Profile>()?;
        }
        Ok(())
    }
    fn adjust(&self, img: &mut RgbImage) {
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
