use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use pfa::render::{Layout, Output, render};

fn tagged(profile: Vec<u8>) -> Vec<u8> {
    let mut data = Vec::new();
    let mut encoder = PngEncoder::new(&mut data);
    encoder.set_icc_profile(profile).unwrap();
    encoder
        .write_image(&[200, 100, 80], 1, 1, ExtendedColorType::Rgb8)
        .unwrap();
    data
}

#[test]
fn display_p3_is_converted_before_rgb565() {
    let p3 = tagged(moxcms::ColorProfile::new_display_p3().encode().unwrap());
    let srgb = tagged(moxcms::ColorProfile::new_srgb().encode().unwrap());
    let render_color = |data: &[u8]| {
        render(data, Output::Rgb565(1, 1), Layout::Fill)
            .unwrap()
            .preview()
            .unwrap()
            .get_pixel(0, 0)
            .0
    };
    let a = render_color(&p3);
    let b = render_color(&srgb);
    assert!(a[0] > b[0] && a[1] < b[1] && a[2] < b[2], "{a:?} {b:?}");
}

#[test]
fn invalid_embedded_colors_are_reported() {
    assert!(render(&tagged(vec![0; 256]), Output::Jpeg(None), Layout::Fill).is_err());
}
