//! Bound YuNet inference to a 640px letterboxed thumbnail. Use only confident
//! boxes for crop framing. Do not persist biometric data.
use image::RgbImage;
use std::sync::OnceLock;
use tract_onnx::prelude::*;
const SIDE: usize = 640;
type Model = TypedRunnableModel<TypedModel>;
static MODEL: OnceLock<Option<Model>> = OnceLock::new();
fn load() -> TractResult<Model> {
    let mut file = std::io::Cursor::new(include_bytes!(
        "../../helpers/models/face_detection_yunet_2023mar.onnx"
    ));
    tract_onnx::onnx()
        .model_for_read(&mut file)?
        .with_input_fact(0, f32::fact([1, 3, SIDE, SIDE]).into())?
        .into_optimized()?
        .into_runnable()
}
// 0.5 keeps a face when sqrt(cls * obj) reaches 0.6.
fn confident(cls: f32, obj: f32) -> bool {
    cls * obj >= 0.6 * 0.6
}
fn run_detector(img: &RgbImage, small: &RgbImage) -> Option<(f32, f32)> {
    let model = MODEL
        .get_or_init(|| {
            load()
                .map_err(|e| eprintln!("Face detector unavailable: {e}"))
                .ok()
        })
        .as_ref()?;
    let scale = SIDE as f32 / img.width().max(img.height()) as f32;
    let mut input = tract_ndarray::Array4::<f32>::zeros((1, 3, SIDE, SIDE));
    for (x, y, p) in small.enumerate_pixels() {
        for c in 0..3 {
            input[[0, c, y as usize, x as usize]] = p[2 - c] as f32;
        }
    }
    let out = model.run(tvec!(input.into_tensor().into())).ok()?;
    let mut boxes: Vec<(f32, f32, f32, f32)> = vec![];
    for (i, stride) in [8usize, 16, 32].into_iter().enumerate() {
        let cls = out[i].as_slice::<f32>().ok()?;
        let obj = out[i + 3].as_slice::<f32>().ok()?;
        let bbox = out[i + 6].as_slice::<f32>().ok()?;
        for (j, (&a, &b)) in cls.iter().zip(obj).enumerate() {
            if !confident(a, b) {
                continue;
            }
            let row = j / (SIDE / stride);
            let col = j % (SIDE / stride);
            let factor = stride as f32 / scale;
            let x = (col as f32 + bbox[4 * j]) * factor;
            let y = (row as f32 + bbox[4 * j + 1]) * factor;
            let bw = bbox[4 * j + 2].exp() * factor;
            let bh = bbox[4 * j + 3].exp() * factor;
            if x > 0. && y > 0. && x < img.width() as f32 && y < img.height() as f32 {
                boxes.push((x - bw / 2., y - bh / 2., x + bw / 2., y + bh / 2.));
            }
        }
    }
    let (x, y, r, b) = boxes
        .into_iter()
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))?;
    Some(((x + r) * 0.5, (y + b) * 0.5))
}
fn infer(img: &RgbImage) -> Option<(f32, f32)> {
    // A second orientation or preview reuses just the framing point. Never
    // hold the cache lock during inference or store the input pixels.
    use sha2::{Digest, Sha256};
    use std::{collections::VecDeque, sync::Mutex};
    type Hit = ([u8; 32], Option<(f32, f32)>);
    static RECENT: Mutex<VecDeque<Hit>> = Mutex::new(VecDeque::new());
    let scale = SIDE as f32 / img.width().max(img.height()) as f32;
    let side = |n: u32| ((n as f32 * scale).round() as u32).clamp(1, SIDE as u32);
    let small = image::imageops::thumbnail(img, side(img.width()), side(img.height()));
    // The detector sees only the thumbnail and the original size.
    let mut digest = Sha256::new();
    digest.update(img.width().to_be_bytes());
    digest.update(img.height().to_be_bytes());
    digest.update(small.as_raw());
    let key = digest.finalize().into();
    if let Some((_, point)) = RECENT.lock().ok()?.iter().find(|v| v.0 == key) {
        return *point;
    }
    let point = run_detector(img, &small);
    let mut cache = RECENT.lock().ok()?;
    cache.push_front((key, point));
    cache.truncate(128);
    point
}
pub fn crop(img: &RgbImage, cw: u32, ch: u32) -> (u32, u32) {
    let (dx, dy) = (img.width() - cw, img.height() - ch);
    if dx + dy >= 16
        && img.width().min(img.height()) >= 100
        && let Some((x, y)) = infer(img)
    {
        return (
            ((x - 0.5 * cw as f32).round() as u32).min(dx),
            ((y - 0.4 * ch as f32).round() as u32).min(dy),
        );
    }
    (dx / 2, dy / 2)
}
#[test]
fn faces_use_the_0_5_confidence_threshold() {
    // 0.5 compared sqrt(cls * obj) with 0.6.
    assert!(confident(0.65, 0.65));
    assert!(!confident(0.55, 0.55));
}
#[test]
fn bundled_model_runs() {
    let model = load().unwrap();
    let out = model
        .run(tvec!(
            tract_ndarray::Array4::<f32>::zeros((1, 3, SIDE, SIDE))
                .into_tensor()
                .into()
        ))
        .unwrap();
    assert_eq!(out.len(), 12);
    assert_eq!(out[0].len(), 6400);
    assert_eq!(out[6].len(), 25600);
    assert_eq!(crop(&RgbImage::new(600, 400), 300, 400), (150, 0));
}
