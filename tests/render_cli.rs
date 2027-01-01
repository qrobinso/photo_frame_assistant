use image::{Rgb, RgbImage};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn render(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pfa"))
        .current_dir(dir)
        .args(["render", "input.png", "--output", "frame.bin"])
        .args(args)
        .output()
        .unwrap()
}

const BARS: [[u8; 3]; 6] = [
    [0, 0, 0],
    [255, 255, 255],
    [255, 255, 0],
    [255, 0, 0],
    [0, 0, 255],
    [0, 255, 0],
];

#[test]
fn native_inks_have_the_firmware_byte_order_on_every_row() {
    // Each strip is two black pixels, two white, etc. Offset alternate rows
    // by one pixel to catch reversed nibbles as well as row-stride mistakes.
    let dir = tempdir().unwrap();
    let image = RgbImage::from_fn(
        1200,
        1600,
        |x, y| Rgb(BARS[((x + y % 2) % 12 / 2) as usize]),
    );
    image.save(dir.path().join("input.png")).unwrap();
    for (kind, even, odd) in [
        (
            "compressed",
            [0x00, 0x11, 0x22, 0x33, 0x55, 0x66],
            [0x01, 0x12, 0x23, 0x35, 0x56, 0x60],
        ),
        (
            "epaper",
            [0xff, 0x00, 0xbb, 0x66, 0xdd, 0x22],
            [0xf0, 0x0b, 0xb6, 0x6d, 0xd2, 0x2f],
        ),
    ] {
        let output = render(dir.path(), &["--type", kind, "--preview", "preview.png"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = dir.path().join("frame.bin");
        assert!(path.exists(), "no {kind} body produced");
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 960_000);
        for (i, chunk) in bytes.as_chunks::<6>().0.iter().enumerate() {
            assert_eq!(*chunk, if i / 100 % 2 == 0 { even } else { odd });
        }
        let preview = image::open(dir.path().join("preview.png"))
            .unwrap()
            .to_rgb8();
        assert!(image == preview);
        fs::remove_file(path).unwrap();
        fs::remove_file(dir.path().join("preview.png")).unwrap();
    }
}

#[test]
fn landscape_rotates_counterclockwise_only_on_the_wire() {
    let dir = tempdir().unwrap();
    let image = RgbImage::from_fn(1600, 1200, |x, y| {
        Rgb(BARS[(x / 800 + 2 * (y / 600)) as usize])
    });
    image.save(dir.path().join("input.png")).unwrap();
    let out = render(
        dir.path(),
        &[
            "--type",
            "epd",
            "--orientation",
            "landscape",
            "--preview",
            "display.png",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = fs::read(dir.path().join("frame.bin")).unwrap();
    assert_eq!(
        [bytes[0], bytes[599], bytes[959400], bytes[959999]],
        [0x00, 0x66, 0xff, 0xbb]
    );
    assert!(
        image::open(dir.path().join("display.png"))
            .unwrap()
            .to_rgb8()
            == image
    );
}

#[test]
fn lcd_uses_big_endian_words_and_jpeg_keeps_requested_dimensions() {
    let dir = tempdir().unwrap();
    RgbImage::from_fn(6, 1, |x, _| Rgb(BARS[x as usize]))
        .save(dir.path().join("input.png"))
        .unwrap();
    let path = dir.path().join("frame.bin");
    let out = render(dir.path(), &["--type", "rgb565", "--size", "6x1"]);
    assert!(out.status.success());
    assert_eq!(
        fs::read(&path).unwrap(),
        [
            0x00, 0x00, 0xff, 0xff, 0xff, 0xe0, 0xf8, 0, 0, 0x1f, 0x07, 0xe0
        ]
    );
    fs::remove_file(&path).unwrap();
    let out = render(dir.path(), &["--type", "jpeg", "--size", "320x240"]);
    assert!(out.status.success());
    let data = fs::read(&path).unwrap();
    assert_eq!(
        image::guess_format(&data).unwrap(),
        image::ImageFormat::Jpeg
    );
    assert_eq!(
        image::load_from_memory(&data)
            .unwrap()
            .to_rgb8()
            .dimensions(),
        (320, 240)
    );
}

#[test]
fn invalid_jobs_and_existing_outputs_are_never_overwritten() {
    let dir = tempdir().unwrap();
    RgbImage::new(1, 1)
        .save(dir.path().join("input.png"))
        .unwrap();
    let path = dir.path().join("frame.bin");
    for args in [
        vec!["--type", "epaper", "--size", "2x2"],
        vec!["--type", "rgb565", "--size", "0x40"],
        vec!["--type", "jpeg", "--size", "4294967295x5000"],
        vec!["--type", "epaper", "--preview", "input.png"],
        vec!["--type", "compressed", "--preview", "frame.bin"],
    ] {
        assert!(!render(dir.path(), &args).status.success(), "{args:?}");
        assert!(!path.exists());
    }
    fs::write(&path, b"keep").unwrap();
    assert!(
        !render(dir.path(), &["--type", "compressed"])
            .status
            .success()
    );
    assert_eq!(fs::read(path).unwrap(), b"keep");
}

#[test]
fn calibrated_profile_changes_preview_without_changing_black_code() {
    let dir = tempdir().unwrap();
    RgbImage::new(3, 4)
        .save(dir.path().join("input.png"))
        .unwrap();
    let profile = "#202020,#bbbbbb,#aaaa00,#990000,#000099,#009900";
    let out = render(
        dir.path(),
        &[
            "--type",
            "compressed",
            "--palette",
            profile,
            "--preview",
            "proof.png",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(dir.path().join("frame.bin")).unwrap(),
        vec![0; 960_000]
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("r2-88c3491ad0b5e981485dee65"));
    let preview = image::open(dir.path().join("proof.png")).unwrap().to_rgb8();
    assert!(preview.pixels().all(|p| p.0 == [32; 3]));
}

#[test]
fn reject_duplicate_inverted_or_incomplete_profiles() {
    let dir = tempdir().unwrap();
    RgbImage::new(3, 4)
        .save(dir.path().join("input.png"))
        .unwrap();
    for profile in [
        "#000000,#ffffff",
        "#000000,#ffffff,#aaaa00,#990000,#000099,#990000",
        "#ffffff,#000000,#aaaa00,#990000,#000099,#009900",
    ] {
        assert!(
            !render(dir.path(), &["--type", "compressed", "--palette", profile])
                .status
                .success()
        );
    }
}

#[test]
fn fit_preserves_all_content_with_black_padding() {
    let dir = tempdir().unwrap();
    RgbImage::from_pixel(1, 1, Rgb([255; 3]))
        .save(dir.path().join("input.png"))
        .unwrap();
    let out = render(
        dir.path(),
        &[
            "--type",
            "rgb565",
            "--size",
            "3x1",
            "--fit",
            "--preview",
            "fit.png",
        ],
    );
    assert!(out.status.success());
    assert_eq!(
        fs::read(dir.path().join("frame.bin")).unwrap(),
        [0, 0, 255, 255, 0, 0]
    );
    assert_eq!(
        image::open(dir.path().join("fit.png"))
            .unwrap()
            .to_rgb8()
            .into_raw(),
        [0, 0, 0, 255, 255, 255, 0, 0, 0]
    );
}

#[test]
fn video_headers_disguised_as_an_image_never_publish_an_artifact() {
    let dir = tempdir().unwrap();
    for brand in [b"isom", b"qt  "] {
        let mut data = b"\x00\x00\x00\x14ftyp".to_vec();
        data.extend(brand);
        data.extend([0; 4]);
        data.extend(brand);
        fs::write(dir.path().join("input.png"), data).unwrap();
        let out = render(
            dir.path(),
            &["--type", "epaper", "--preview", "preview.png"],
        );
        assert!(!out.status.success());
        assert!(!dir.path().join("frame.bin").exists());
        assert!(!dir.path().join("preview.png").exists());
    }
}

#[test]
fn preview_rejects_truncation_and_unknown_panel_codes() {
    use pfa::render::{Panel, Profile};
    for panel in [Panel::Waveshare, Panel::Seeed] {
        let mut body = vec![0; 960_000];
        assert!(panel.decode(&body[1..], Profile::default()).is_err());
        body[959_999] = 0x04;
        assert!(panel.decode(&body, Profile::default()).is_err());
    }
}

#[test]
fn frame_bodies_match_0_5_byte_for_byte() {
    // SHA-256 of the bodies made by the 0.5 Python converters at 1dc46ea.
    use sha2::{Digest, Sha256};
    let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let dir = tempdir().unwrap();
    for (kind, orientation, expected) in [
        (
            "compressed",
            "portrait",
            "7365a8af472aa430d5c351027e112c8032d2d80667d6cbe8e83847e5a0e16e88",
        ),
        (
            "epaper",
            "portrait",
            "608b98cbc20242775ea402c11078f51be934697b3b9eb5d02e79798f50c48068",
        ),
        (
            "compressed",
            "landscape",
            "ea87bb73270dbb27db6f82d4a0b404f99b931bfb2ce859592639d7450b34a9c4",
        ),
        (
            "epaper",
            "landscape",
            "7fab3f63b67f391139ad7c6aafc8a6ec9eb32fbdaa38594aa50a0a4ae787d671",
        ),
        (
            "rgb565",
            "portrait",
            "3929f30b0111feec9e1f19fbc5e047de102e81b132f1442d5304098409841232",
        ),
    ] {
        let chart = match (kind, orientation) {
            ("rgb565", _) => {
                RgbImage::from_fn(320, 240, |x, y| Rgb([x as u8, y as u8, (x + 3 * y) as u8]))
            }
            (_, o) => {
                let (w, h) = if o == "portrait" {
                    (1200, 1600)
                } else {
                    (1600, 1200)
                };
                RgbImage::from_fn(w, h, |x, y| {
                    Rgb(BARS[((x / 13 + y / 31 + x % 2) % 6) as usize])
                })
            }
        };
        chart.save(dir.path().join("input.png")).unwrap();
        let args = ["--type", kind, "--orientation", orientation];
        let output = render(dir.path(), &args[..if kind == "rgb565" { 2 } else { 4 }]);
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{err}");
        let path = dir.path().join("frame.bin");
        let digest = Sha256::digest(fs::read(&path).unwrap());
        assert_eq!(hex(&digest), expected, "{kind} {orientation}");
        if kind != "rgb565" {
            let tag = [if kind == "compressed" { 1 } else { 2 }];
            let token = Sha256::new()
                .chain_update(b"pfa2")
                .chain_update(tag)
                .chain_update(digest)
                .chain_update([0; 8])
                .finalize();
            let token = format!("r2-{}", &hex(&token)[..24]);
            assert!(String::from_utf8_lossy(&output.stdout).contains(&token));
        }
        fs::remove_file(path).unwrap();
    }
}
