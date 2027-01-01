//! All SVG markup, coordinates, colors and icons come from this module.
//! External values appear only as escaped character data.
use super::{
    Content, Snapshot,
    boards::{Board, Row},
    photos::Photo,
    weather::Weather,
};
use crate::render::{self as renderer, Layout};
use image::{GrayImage, RgbImage, codecs::jpeg::JpegEncoder};
use resvg::{tiny_skia, usvg};
use std::{fmt::Write, sync::LazyLock};

const REGULAR: &[u8] = include_bytes!("../../static/fonts/OpenSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../static/fonts/OpenSans-SemiBold.ttf");
const FALLBACK: &[u8] = include_bytes!("../../static/fonts/Roboto-Regular.ttf");
static OPTIONS: LazyLock<usvg::Options<'static>> = LazyLock::new(|| {
    let mut options = usvg::Options {
        font_family: "Open Sans".into(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    for font in [REGULAR, BOLD, FALLBACK] {
        options.fontdb_mut().load_font_data(font.to_vec());
    }
    options
});

fn measure(s: &str, size: i32, bold: bool) -> f32 {
    static FACES: LazyLock<[rustybuzz::Face<'static>; 2]> = LazyLock::new(|| {
        [REGULAR, BOLD].map(|f| rustybuzz::Face::from_slice(f, 0).expect("Invalid embedded font"))
    });
    let face = &FACES[bold as usize];
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(s);
    buffer.guess_segment_properties();
    let run = rustybuzz::shape(face, &[], buffer);
    let units = run
        .glyph_positions()
        .iter()
        .map(|p| p.x_advance)
        .sum::<i32>();
    units as f32 * size as f32 / face.units_per_em() as f32
}

fn wrap(value: &str, width: i32, size: i32, bold: bool, limit: usize) -> Vec<String> {
    let mut s = String::new();
    for ch in value.chars().take(2048) {
        if ch.is_whitespace() {
            if !s.ends_with(' ') {
                s.push(' ');
            }
        } else if !ch.is_control() && !matches!(ch, '\u{fffe}' | '\u{ffff}') {
            s.push(ch);
        }
    }
    let mut rest = s.trim();
    let mut lines = vec![];
    for index in 0..limit {
        if rest.is_empty() {
            break;
        }
        // Limit the span shaped for a single line, including unbroken URLs.
        let cuts: Vec<_> = rest
            .char_indices()
            .map(|(i, _)| i)
            .chain([rest.len()])
            .take(180)
            .collect();
        let fits = |s: &str| measure(s, size, bold) <= width as f32 - 4.;
        if cuts.last() == Some(&rest.len()) && fits(rest) {
            lines.push(rest.to_string());
            break;
        }
        let last = index + 1 == limit;
        let cut = cuts.partition_point(|&i| {
            if last {
                fits(&format!("{}…", &rest[..i]))
            } else {
                fits(&rest[..i])
            }
        });
        let mut end = cuts[cut.saturating_sub(1).max(1)];
        if let Some(space) = rest[..end].rfind(' ')
            && space > end / 2
        {
            end = space;
        }
        let mut line = rest[..end].trim_end().to_owned();
        if last {
            line.push('…');
        }
        lines.push(line);
        rest = rest[end..].trim_start();
    }
    lines
}

type Color = &'static str;
#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    card: Color,
    fg: Color,
    muted: Color,
    accent: Color,
}
fn palette(theme: &str, content: &Content) -> Palette {
    let (bg, card, fg, muted, accent) = match (theme, content) {
        ("sunrise", _) => ("#ff7043", "#ff7043", "#fff8e1", "#fff8e1", "#ffcc02"),
        ("midnight", _) => ("#0d0d1a", "#0d0d1a", "#c0c0e0", "#c0c0e0", "#7878ef"),
        ("orange", _) => ("#1a0d08", "#2d1508", "#f5e6df", "#dea987", "#ff6b35"),
        ("sepia", _) => ("#1a1510", "#2e2418", "#e8dcc8", "#bbad94", "#e8c078"),
        ("light", Content::Clock { .. }) => ("#f4f4f0", "#fff", "#1a1a2e", "#303050", "#4a3fbf"),
        (_, Content::Clock { .. }) => ("#1a1a2e", "#1a1a2e", "#e0e0f0", "#d0d0ee", "#998aff"),
        ("light", Content::Weather(_)) => ("#eef2f8", "#fff", "#1a1f30", "#566583", "#2563eb"),
        (_, Content::Weather(_)) => ("#0b0f1a", "#141928", "#e8eaf6", "#a4b0cc", "#82aaff"),
        ("light", Content::Board(b)) if b.kicker == "ON THIS DAY IN HISTORY" => {
            ("#f4f4f8", "#fff", "#1a1a2e", "#666688", "#5b4fcf")
        }
        (_, Content::Board(b)) if b.kicker == "ON THIS DAY IN HISTORY" => {
            ("#0d0d14", "#17172a", "#e8e8f5", "#b0b0cc", "#a89bff")
        }
        ("light", _) => ("#f0f0f5", "#fff", "#1a1a2e", "#666688", "#c0392b"),
        (_, Content::Board(b)) if b.kicker == "PRODUCT HUNT" => {
            ("#0d0d14", "#1e1e2e", "#e8e8f0", "#bbbbee", "#ff8c6b")
        }
        _ => ("#0f0f1a", "#1e1e30", "#e8e8f0", "#aaaacc", "#fa5971"),
    };
    Palette {
        bg,
        card,
        fg,
        muted,
        accent,
    }
}

struct Canvas {
    svg: String,
    glyphs: String,
    w: i32,
    h: i32,
    p: Palette,
}
impl Canvas {
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color) {
        write!(
            self.svg,
            "<rect x='{x}' y='{y}' width='{w}' height='{h}' rx='{r}' fill='{color}'/>"
        )
        .unwrap();
    }
    fn line(
        &mut self,
        (x, y): (i32, i32),
        size: i32,
        color: Color,
        bold: bool,
        center: bool,
        s: &str,
    ) {
        let weight = if bold { 600 } else { 400 };
        let anchor = if center { "middle" } else { "start" };
        let value = s
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        write!(self.glyphs,"<text x='{x}' y='{y}' font-family='Open Sans, Roboto' font-weight='{weight}' text-anchor='{anchor}' font-size='{size}' fill='{color}'>{value}</text>").unwrap();
    }
    fn label(&mut self, pos: (i32, i32), width: i32, size: i32, color: Color, bold: bool, s: &str) {
        if let Some(line) = wrap(s, width, size, bold, 1).first() {
            self.line(pos, size, color, bold, false, line);
        }
    }
    fn center(&mut self, pos: (i32, i32), width: i32, size: i32, color: Color, s: &str) {
        if let Some(line) = wrap(s, width, size, true, 1).first() {
            self.line(pos, size, color, true, true, line);
        }
    }

    fn clock(&mut self, time: &str, date: &str, zone: &str) {
        let (x, y) = (self.w / 2, self.h / 2);
        self.center((x, y - 40), self.w - 80, self.w / 3, self.p.fg, time);
        self.rect(x - 75, y + 42, 150, 6, 3, self.p.accent);
        self.center((x, y + 180), self.w - 72, 62, self.p.muted, date);
        self.center(
            (x, y + 260),
            self.w - 72,
            30,
            self.p.accent,
            &zone.to_uppercase(),
        );
    }

    fn board(&mut self, b: &Board) {
        let p = self.p;
        self.label((60, 65), self.w - 120, 26, p.accent, true, &b.kicker);
        self.label((60, 145), self.w - 120, 62, p.fg, true, &b.title);
        self.label((60, 195), self.w - 120, 25, p.muted, false, &b.subtitle);
        self.rect(60, 220, self.w - 120, 4, 2, p.accent);
        if b.rows.is_empty() {
            self.center(
                (self.w / 2, self.h / 2),
                self.w - 120,
                42,
                p.muted,
                "No games scheduled today",
            );
            return;
        }
        let n = b.rows.len() as i32;
        let cols = if n > 10 || self.w > self.h && n > 5 {
            2
        } else {
            1
        };
        let count = (n + cols - 1) / cols;
        let step = ((self.h - 280) / count).min(290);
        let width = (self.w - 100) / cols - 20;
        for (i, row) in b.rows.iter().enumerate() {
            let x = 60 + (i as i32 / count) * (width + 20);
            let y = 250 + i as i32 % count * step;
            let h = step - 12;
            let size = ((h - 13) / 4).clamp(15, 32);
            let small = (size * 3 / 4).max(14);
            let accent = match row {
                Row::Game { state, .. } => match state.as_str() {
                    "in" => "#53df8e",
                    "post" => p.muted,
                    _ => "#7caafc",
                },
                _ => p.accent,
            };
            self.rect(x, y, width, h, 12, p.card);
            self.rect(x, y + 8, 5, h - 16, 2, accent);
            match row {
                Row::Headline { source, title } => {
                    let source = if source.is_empty() { "NEWS" } else { source };
                    self.label(
                        (x + 24, y + small + 10),
                        width - 48,
                        small,
                        accent,
                        true,
                        &source.to_uppercase(),
                    );
                    let dy = size * 5 / 4;
                    let count = ((h - small - 22) / dy).max(1) as usize;
                    for (j, line) in wrap(title, width - 48, size, false, count)
                        .iter()
                        .enumerate()
                    {
                        self.line(
                            (x + 24, y + small + 12 + dy * (j as i32 + 1)),
                            size,
                            p.fg,
                            false,
                            false,
                            line,
                        );
                    }
                }
                Row::Event { year, text } => {
                    let left = if width > 800 { 125 } else { 88 };
                    self.center(
                        (x + left / 2, y + 10 + size),
                        left - 12,
                        small,
                        accent,
                        &year.to_string(),
                    );
                    let count = ((h - 16) / (size * 5 / 4)).max(1) as usize;
                    for (j, line) in wrap(text, width - left - 20, size, false, count)
                        .iter()
                        .enumerate()
                    {
                        self.line(
                            (x + left, y + 10 + size + j as i32 * (size * 5 / 4)),
                            size,
                            p.fg,
                            false,
                            false,
                            line,
                        );
                    }
                }
                Row::Product {
                    name,
                    tagline,
                    meta,
                } => {
                    let left = if width > 800 { 95 } else { 65 };
                    self.center(
                        (x + left / 2, y + size + 8),
                        left - 10,
                        small,
                        accent,
                        &format!("#{}", i + 1),
                    );
                    self.label(
                        (x + left, y + size + 8),
                        width - left - 12,
                        size,
                        p.fg,
                        true,
                        name,
                    );
                    self.label(
                        (x + left, y + h / 2 + size / 3),
                        width - left - 12,
                        size - 1,
                        p.muted,
                        false,
                        tagline,
                    );
                    self.label(
                        (x + left, y + h - 10),
                        width - left - 12,
                        small,
                        accent,
                        true,
                        meta,
                    );
                }
                Row::Game {
                    away,
                    home,
                    state,
                    detail,
                } => {
                    for (team, offset) in [(away, 1), (home, 3)] {
                        let cx = x + width * offset / 4;
                        let color = if team.won { accent } else { p.fg };
                        self.center(
                            (cx, y + size + 10),
                            width / 2 - 45,
                            size,
                            color,
                            &format!("{}   {}", team.code, team.score),
                        );
                        self.center(
                            (cx, y + h / 2 + small / 2),
                            width / 2 - 45,
                            small,
                            p.muted,
                            &team.name,
                        );
                    }
                    self.center((x + width / 2, y + size + 10), 55, small, p.muted, "@");
                    let status = match state.as_str() {
                        "in" => "LIVE",
                        "post" => "FINAL",
                        _ => "SCHEDULED",
                    };
                    self.center(
                        (x + width / 2, y + h - 10),
                        width - 36,
                        small,
                        accent,
                        &format!("{status}   {detail}"),
                    );
                }
            }
        }
    }

    fn icon(&mut self, cx: i32, cy: i32, size: i32, code: &str) {
        let scale = size as f32 / 100.;
        let kind = code.get(..2).unwrap_or("");
        write!(
            self.svg,
            "<g transform='translate({} {}) scale({scale})'>",
            cx - size / 2,
            cy - size / 2
        )
        .unwrap();
        if matches!(kind, "01" | "02") {
            let x = if kind == "01" { 50 } else { 34 };
            if code.ends_with('n') {
                write!(self.svg,"<path transform='translate({x} 42)' fill='#a0bdeb' d='M0 -28 A28 28 0 1 0 28 0 A24 24 0 0 1 0 -28'/>").unwrap();
            } else {
                write!(self.svg, "<circle cx='{x}' cy='42' r='25' fill='#ffbb39'/>").unwrap();
                for angle in (0..360).step_by(45) {
                    write!(self.svg,"<path transform='translate({x} 42) rotate({angle})' d='M0 31V39' stroke='#ffbb39' stroke-width='5'/>").unwrap();
                }
            }
        }
        if kind != "01" {
            self.svg.push_str("<path fill='#92acd0' d='M22 67 A17 17 0 1 1 26 33 A24 24 0 0 1 72 36 A16 16 0 1 1 76 67Z'/>");
        }
        self.svg.push_str(match kind{
            "09"|"10"=>"<path stroke='#4e9ef7' stroke-width='5' d='M32 72l-8 18 M54 72l-8 18 M76 72l-8 18'/>",
            "11"=>"<path fill='#ffbb39' d='M51 50h16L53 72h10L38 99l7-23H34Z'/>",
            "13"=>"<path stroke='#92acd0' stroke-width='7' stroke-linecap='round' d='M28 78h1 M48 88h1 M68 78h1'/>",
            "50"=>"<path stroke='#92acd0' stroke-width='5' d='M15 77h70 M25 88h50'/>",_=>""
        });
        self.svg.push_str("</g>");
    }
    fn weather(&mut self, w: &Weather) {
        let p = self.p;
        let wide = self.w > self.h;
        self.label((60, 86), self.w - 420, 50, p.fg, true, &w.place);
        self.label((self.w - 340, 80), 290, 24, p.muted, false, &w.updated);
        let height = if wide { 285 } else { 395 };
        self.rect(60, 140, self.w - 120, height, 24, p.card);
        let y = 140 + height / 2;
        self.icon(self.w / 4, y, if wide { 220 } else { 285 }, &w.icon);
        let x = self.w * 2 / 5;
        self.label((x, y), self.w - x - 80, 112, p.fg, true, &w.temperature);
        self.label(
            (x, y + 56),
            self.w - x - 80,
            38,
            p.accent,
            true,
            &w.description,
        );
        self.label(
            (x, y + 100),
            self.w - x - 80,
            26,
            p.muted,
            false,
            &format!("Feels like {}", w.feels),
        );
        let start = height + 230;
        let step = if wide { 126 } else { 168 };
        self.label((60, start - 28), 400, 24, p.accent, true, "DETAILS");
        let labels = [
            "Humidity",
            "Wind",
            "Pressure",
            "Visibility",
            "Sunrise",
            "Sunset",
        ];
        let width = (self.w - 104) / 3;
        for (i, (key, value)) in labels.iter().zip(&w.stats).enumerate() {
            let (x, y) = (60 + i as i32 % 3 * width, start + i as i32 / 3 * step);
            self.rect(x, y, width - 16, step - 16, 16, p.card);
            self.label((x + 24, y + step / 3), width - 56, 23, p.muted, false, key);
            self.label(
                (x + 24, y + step * 2 / 3 + 6),
                width - 56,
                34,
                p.fg,
                true,
                value,
            );
        }
        let start = start + step * 2 + 78;
        self.label((60, start - 28), 600, 24, p.accent, true, "5-DAY FORECAST");
        let width = (self.w - 104) / 5;
        let height = self.h - start - 60;
        for (i, day) in w.days.iter().take(5).enumerate() {
            let x = 60 + i as i32 * width;
            self.rect(x, start, width - 16, height, 16, p.card);
            let cx = x + width / 2 - 8;
            self.center((cx, start + 55), width - 24, 30, p.muted, &day.weekday);
            self.icon(cx, start + height * 2 / 5, (height / 3).min(150), &day.icon);
            self.center((cx, start + height - 80), width - 24, 34, p.fg, &day.high);
            self.center((cx, start + height - 32), width - 24, 28, p.muted, &day.low);
        }
    }

    fn caption(&mut self, photo: &Photo) {
        match photo {
            Photo::Unsplash { photographer } if !photographer.is_empty() => {
                self.rect(0, self.h - 70, self.w, 70, 0, "#13151bcc");
                self.label(
                    (30, self.h - 24),
                    self.w - 60,
                    26,
                    "#fff",
                    false,
                    &format!("Photo by {photographer} on Unsplash"),
                );
            }
            Photo::Nasa {
                title,
                explanation,
                credit,
            } => {
                let lines = wrap(explanation, self.w - 64, 25, false, 5);
                let top = self.h - 147 - lines.len() as i32 * 36;
                self.rect(0, top, self.w, self.h - top, 0, "#090b12da");
                self.rect(0, top, self.w, 5, 0, "#fc3d21");
                self.label((32, top + 57), self.w - 64, 36, "#fff", true, title);
                for (i, line) in lines.iter().enumerate() {
                    self.line(
                        (32, top + 101 + i as i32 * 36),
                        25,
                        "#ddd",
                        false,
                        false,
                        line,
                    );
                }
                self.label((32, self.h - 31), self.w - 64, 23, "#ccc", true, credit);
            }
            _ => (),
        }
    }

    fn composite(
        mut self,
        mut pixels: RgbImage,
        mask: Option<&mut GrayImage>,
    ) -> Result<RgbImage, String> {
        let mut layer = tiny_skia::Pixmap::new(self.w as u32, self.h as u32)
            .ok_or("Invalid plugin dimensions")?;
        if let Some(mask) = mask {
            // Rasterize the same shaped glyphs in isolation so even faint
            // antialiased edges are protected without masking the whole photo.
            let markup = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{}' height='{}'>{}</svg>",
                self.w, self.h, self.glyphs
            );
            let text =
                usvg::Tree::from_str(&markup, &OPTIONS).map_err(|_| "Invalid plugin text")?;
            resvg::render(&text, tiny_skia::Transform::identity(), &mut layer.as_mut());
            for (dst, src) in mask.iter_mut().zip(layer.data().as_chunks::<4>().0) {
                *dst = if src[3] > 0 { 255 } else { 0 };
            }
            layer.fill(tiny_skia::Color::TRANSPARENT);
        }
        self.svg.push_str(&self.glyphs);
        self.svg.push_str("</svg>");
        let tree = usvg::Tree::from_str(&self.svg, &OPTIONS)
            .map_err(|_| "Could not lay out plugin content")?;
        resvg::render(&tree, tiny_skia::Transform::identity(), &mut layer.as_mut());
        // tiny-skia's RGBA is premultiplied. Composite captions only after
        // the source photo has been oriented, cropped and resampled.
        for (dst, src) in pixels.pixels_mut().zip(layer.data().as_chunks::<4>().0) {
            let transparency = u16::from(255 - src[3]);
            for (bg, &fg) in dst.0.iter_mut().zip(src) {
                *bg = fg.saturating_add(((transparency * u16::from(*bg) + 127) / 255) as u8);
            }
        }
        Ok(pixels)
    }
}

pub(super) fn dimensions(landscape: bool) -> (u32, u32) {
    if landscape {
        (1600, 1200)
    } else {
        (1200, 1600)
    }
}

pub(super) fn render(
    snapshot: &Snapshot,
    landscape: bool,
    mask: Option<&mut GrayImage>,
) -> Result<Vec<u8>, String> {
    if snapshot.revision != super::REVISION {
        return Err("Unsupported plugin snapshot revision".into());
    }
    let (width, height) = dimensions(landscape);
    let (w, h) = (width as i32, height as i32);
    let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>");
    let p = palette(&snapshot.theme, &snapshot.content);
    let mut canvas = Canvas {
        svg,
        glyphs: String::new(),
        w,
        h,
        p,
    };
    let pixels = if let Content::Photo(kind) = &snapshot.content {
        let mut photo = renderer::decode(&snapshot.asset).map_err(|_| "Invalid plugin photo")?;
        if matches!(kind, Photo::FrontPage) {
            let crop_h = (photo.width() * height / width).max(1);
            if crop_h < photo.height() {
                photo = image::imageops::crop_imm(&photo, 0, 0, photo.width(), crop_h).to_image();
            }
        }
        let photo = renderer::compose(photo, (width, height), Layout::Fill)
            .map_err(|_| "Could not size plugin photo")?;
        if matches!(kind, Photo::Nasa { .. } | Photo::Unsplash { .. }) {
            canvas.caption(kind);
            canvas.composite(photo, mask)?
        } else {
            photo
        }
    } else {
        canvas.rect(0, 0, w, h, 0, p.bg);
        match &snapshot.content {
            Content::Clock { time, date, zone } => canvas.clock(time, date, zone),
            Content::Board(board) => canvas.board(board),
            Content::Weather(weather) => canvas.weather(weather),
            Content::Photo(_) => unreachable!(),
        }
        canvas.composite(RgbImage::new(width, height), mask)?
    };
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 92)
        .encode_image(&pixels)
        .map_err(|_| "Could not encode plugin JPEG")?;
    Ok(jpeg)
}
