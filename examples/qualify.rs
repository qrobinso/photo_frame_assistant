//! Offline panel qualification. A chart is packed directly from ink codes,
//! bypassing tone mapping, resizing and dithering entirely.
use clap::{Parser, Subcommand, ValueEnum};
use image::{Rgb, RgbImage};
use palette::{Lab, color_difference::Ciede2000};
use pfa::render::{Panel, Profile};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{error::Error, fs, path::PathBuf};

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    Chart { panel: Device, folder: PathBuf },
    Score { measurements: PathBuf },
}
#[derive(ValueEnum, Clone, Copy)]
enum Device {
    Waveshare,
    Seeed,
}
fn chart(device: Device, folder: PathBuf) -> Result<(), Box<dyn Error>> {
    let (panel, codes, id) = match device {
        Device::Waveshare => (Panel::Waveshare, [0u8, 1, 2, 3, 5, 6], "waveshare-v2"),
        Device::Seeed => (Panel::Seeed, [15, 0, 11, 6, 13, 2], "seeed-v3"),
    };
    let mut patterns: Vec<(usize, usize, usize)> = vec![];
    for a in 0..6 {
        patterns.push((a, a, 4));
    }
    for a in 0..6 {
        for b in a + 1..6 {
            for n in 1..4 {
                patterns.push((a, b, n));
            }
        }
    }
    // Additional edge and center replicates. 8 x 8 cells, 150 x 200 each.
    for k in 0..13 {
        patterns.push((k % 6, k % 6, 4));
    }
    let mut manifest = vec![];
    fs::create_dir(&folder)?;
    for mode in ["horizontal", "vertical", "interleaved"] {
        let mut bytes = vec![codes[1] * 17; 960000];
        let mut patches = vec![];
        let mut mask = RgbImage::from_pixel(1200, 1600, Rgb([255; 3]));
        let mut set = |x: usize, y: usize, k: usize| {
            let i = y * 600 + x / 2;
            if x.is_multiple_of(2) {
                bytes[i] = (bytes[i] & 15) | (codes[k] << 4);
            } else {
                bytes[i] = (bytes[i] & 240) | codes[k];
            }
            mask.put_pixel(
                x as u32,
                y as u32,
                Rgb([
                    [0; 3],
                    [255; 3],
                    [255, 255, 0],
                    [255, 0, 0],
                    [0, 0, 255],
                    [0, 255, 0],
                ][k]),
            );
        };
        for (i, &(a, b, n)) in patterns.iter().enumerate() {
            let x = 150 * (i % 8) + 15;
            let y = 200 * (i / 8) + 40;
            for dy in 0..120 {
                for dx in 0..120 {
                    let phase = match mode {
                        "horizontal" => dy % 4,
                        "vertical" => dx % 4,
                        _ => [[0, 2], [3, 1]][dy % 2][dx % 2],
                    };
                    set(x + dx, y + dy, if phase < n { a } else { b });
                }
            }
            patches.push(json!({"id":i,"xywh":[x,y,120,120],"inks":[a,b],"codes":[codes[a],codes[b]],"coverage_a":n as f32/4.}));
        }
        for y in 0..24 {
            for x in 0..24 - y {
                set(x, y, 0);
            }
        }
        assert!(panel.decode(&bytes, Profile::default())? == mask);
        let file = format!("{id}-{mode}");
        fs::write(folder.join(format!("{file}.bin")), &bytes)?;
        mask.save(folder.join(format!("{file}.png")))?;
        manifest.push(json!({"chart":file,"pattern":mode,"sha256":format!("{:x}",Sha256::digest(bytes)),"patches":patches}));
    }
    fs::write(
        folder.join("manifest.json"),
        serde_json::to_vec_pretty(
            &json!({"panel":id,"revision":1,"inks":["black","white","yellow","red","blue","green"],"codes":codes,"charts":manifest}),
        )?,
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    panel: String,
    repeatability: f64,
    patches: Vec<Patch>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    id: String,
    group: String,
    reachable: bool,
    target: [f64; 3],
    python: [f64; 3],
    legacy: [f64; 3],
    candidate: [f64; 3],
    predicted: Option<[f64; 3]>,
}
fn diff(a: [f64; 3], b: [f64; 3]) -> f64 {
    let lab = |[l, a, b]: [f64; 3]| Lab::<palette::white_point::D65, f64>::new(l, a, b);
    lab(a).difference(lab(b))
}
fn summary(mut x: Vec<f64>) -> [f64; 2] {
    x.sort_by(f64::total_cmp);
    let n = x.len();
    [
        (x[(n - 1) / 2] + x[n / 2]) / 2.,
        x[(95 * n).div_ceil(100) - 1],
    ]
}
fn score(trial: Trial) -> Result<serde_json::Value, Box<dyn Error>> {
    let eps = trial.repeatability;
    if trial.patches.is_empty() || eps < 0. || trial.panel.trim().is_empty() {
        return Err("Invalid trial".into());
    }
    let mut groups = json!({});
    let mut unique = std::collections::HashSet::new();
    let mut pairs = vec![];
    for p in &trial.patches {
        if !unique.insert(&p.id) || p.id.trim().is_empty() {
            return Err("Patch IDs must be unique".into());
        }
        for color in [p.target, p.python, p.legacy, p.candidate]
            .into_iter()
            .chain(p.predicted)
        {
            if !(0.0..=100.).contains(&color[0]) || color[1..].iter().any(|v| v.abs() > 200.) {
                return Err("Invalid Lab measurement".into());
            }
        }
        let [a, b, c] = [p.python, p.legacy, p.candidate].map(|v| diff(v, p.target));
        let signed: Vec<_> = p
            .candidate
            .iter()
            .zip(p.target)
            .map(|(x, y)| x - y)
            .collect();
        pairs.push(json!({"id":p.id,"reachable":p.reachable,"group":p.group,"python":a,"legacy":b,"candidate":c,"model_error":p.predicted.map(|v|diff(v,p.candidate)),"signed_lab":signed,"change_vs_python":c-a,"change_vs_legacy":c-b,"investigate":c>a.min(b)+2.}));
    }
    let mut gate = trial.patches.len() >= 48;
    for group in ["reachable", "unreachable", "skin", "neutral"] {
        let set: Vec<_> = trial
            .patches
            .iter()
            .filter(|p| match group {
                "reachable" => p.reachable,
                "unreachable" => !p.reachable,
                _ => p.group == group,
            })
            .collect();
        if set.is_empty() {
            gate = false;
            continue;
        }
        let [a, b, c] = [0, 1, 2].map(|n| {
            summary(
                set.iter()
                    .map(|p| diff([p.python, p.legacy, p.candidate][n], p.target))
                    .collect(),
            )
        });
        let best = if a[0] <= b[0] { a } else { b };
        let pass = match group {
            "reachable" => c[0] <= best[0] * 0.90 && best[0] - c[0] > eps && c[1] <= best[1] + 1.,
            "unreachable" => true,
            _ => c[0] <= best[0] + eps,
        };
        gate &= pass;
        groups[group] =
            json!({"count":set.len(),"python":a,"legacy":b,"candidate":c,"within_limits":pass});
    }
    Ok(
        json!({"panel":trial.panel,"units":"CIEDE2000","statistics":["median","p95"],"groups":groups,"patch_thresholds_met":gate,"patches":pairs}),
    )
}
fn main() -> Result<(), Box<dyn Error>> {
    match Args::parse().command {
        Action::Chart { panel, folder } => chart(panel, folder),
        Action::Score { measurements } => {
            let report = score(serde_json::from_slice(&fs::read(measurements)?)?)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
    }
}
#[test]
fn sharma_reference() {
    for (a, b, expected) in [
        ([50., 2.6772, -79.7751], [50., 0., -82.7485], 2.0425),
        ([50., 0., 0.], [50., -1., 2.], 2.3669),
        ([50., 2.49, -0.001], [50., -2.49, 0.0009], 7.1792),
    ] {
        assert!((diff(a, b) - expected).abs() < 0.0001);
    }
}
#[test]
fn charts_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    for (n, panel) in [Device::Seeed, Device::Waveshare].into_iter().enumerate() {
        chart(panel, dir.path().join(n.to_string())).unwrap();
    }
}
