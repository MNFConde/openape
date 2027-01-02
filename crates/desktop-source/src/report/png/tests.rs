use super::*;
use crate::analysis::{Chart, Histogram};

fn pixel(raster: &Raster, x: usize, y: usize) -> [u8; 3] {
    let index = (y * raster.width + x) * 3;
    raster.pixels[index..index + 3]
        .try_into()
        .expect("RGB pixel")
}

#[test]
fn raster_pixel_and_half_open_fill_respect_each_image_edge() {
    let mut raster = Raster::new(3, 2);
    let ink = Rgb(7, 19, 31);
    raster.set_pixel(-1, 0, ink);
    raster.set_pixel(0, -1, ink);
    raster.set_pixel(3, 0, ink);
    raster.set_pixel(0, 2, ink);
    assert_eq!(pixel(&raster, 0, 0), [255; 3]);

    raster.fill_rect_px(-1, 0, 2, 1, ink);
    assert_eq!(pixel(&raster, 0, 0), [7, 19, 31]);
    assert_eq!(pixel(&raster, 1, 0), [7, 19, 31]);
    assert_eq!(pixel(&raster, 2, 0), [255; 3]);
    assert_eq!(pixel(&raster, 0, 1), [255; 3]);

    raster.fill_rect_px(1, 1, 3, 2, ink);
    assert_eq!(pixel(&raster, 1, 1), [7, 19, 31]);
    assert_eq!(pixel(&raster, 2, 1), [7, 19, 31]);
}

#[test]
fn scaled_blit_uses_nearest_source_pixels_and_clips_destination() {
    let mut source = Raster::new(2, 2);
    source.set_pixel(0, 0, Rgb(1, 0, 0));
    source.set_pixel(1, 0, Rgb(2, 0, 0));
    source.set_pixel(0, 1, Rgb(3, 0, 0));
    source.set_pixel(1, 1, Rgb(4, 0, 0));
    let mut target = Raster::new(3, 2);
    target.blit_scaled(&source, 1, 0, 4, 2);
    assert_eq!(pixel(&target, 0, 0), [255; 3]);
    assert_eq!(pixel(&target, 1, 0), [1, 0, 0]);
    assert_eq!(pixel(&target, 2, 0), [1, 0, 0]);
    assert_eq!(pixel(&target, 1, 1), [3, 0, 0]);
    assert_eq!(pixel(&target, 2, 1), [3, 0, 0]);

    let before = target.pixels.clone();
    target.blit_scaled(&Raster::new(0, 2), 0, 0, 3, 2);
    target.blit_scaled(&source, 0, 0, 0, 2);
    assert_eq!(target.pixels, before);
}

#[test]
fn png_metadata_rejects_invalid_keywords_without_dropping_valid_ones() {
    let png = Raster::new(1, 1).encode_png(&[
        (String::new(), "empty".into()),
        ("x".repeat(80), "long".into()),
        ("键".into(), "non-ascii".into()),
        ("Title".into(), "kept".into()),
    ]);
    assert!(png.windows(4).any(|part| part == b"iTXt"));
    assert!(png.windows(9).any(|part| part == b"Title\0\0\0\0"));
    assert!(!png.windows(5).any(|part| part == b"empty"));
    assert!(!png.windows(4).any(|part| part == b"long"));
    assert!(!png.windows("键".len()).any(|part| part == "键".as_bytes()));
}

#[test]
fn png_has_real_signature_chunks_and_metadata() {
    let chart = Chart::Histogram(Histogram {
        id: "xcp:rpm".to_owned(),
        unit: "rpm".to_owned(),
        bins: Vec::new(),
        total: 0,
        missing: 3,
    });
    let bytes = render_chart(&chart, None);
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(bytes.windows(4).any(|window| window == b"IHDR"));
    assert!(bytes.windows(4).any(|window| window == b"IDAT"));
    assert!(bytes.windows(4).any(|window| window == b"IEND"));
    assert!(bytes.windows(6).any(|window| window == b"xcp:rp"));
    assert!(bytes.windows(15).any(|window| window == b"CoverageNumerat"));
    assert!(bytes.windows(3).any(|window| window == b"0/3"));
}

#[test]
fn png_streams_valid_stored_zlib_blocks() {
    let mut raster = Raster::new(3, 2);
    raster.set_pixel(0, 0, Rgb(1, 2, 3));
    raster.set_pixel(2, 1, Rgb(4, 5, 6));
    let png = raster.encode_png(&[]);
    let type_pos = png
        .windows(4)
        .position(|window| window == b"IDAT")
        .expect("IDAT chunk");
    let length =
        u32::from_be_bytes(png[type_pos - 4..type_pos].try_into().expect("IDAT length")) as usize;
    let data = &png[type_pos + 4..type_pos + 4 + length];
    assert_eq!(&data[..2], &[0x78, 0x01]);
    let mut cursor = 2usize;
    let mut raw = Vec::new();
    let mut final_block = false;
    while !final_block {
        let header = data[cursor];
        final_block = header & 1 != 0;
        assert_eq!(header & 0xfe, 0);
        let len = u16::from_le_bytes([data[cursor + 1], data[cursor + 2]]);
        let nlen = u16::from_le_bytes([data[cursor + 3], data[cursor + 4]]);
        assert_eq!(nlen, !len);
        let start = cursor + 5;
        let end = start + usize::from(len);
        raw.extend_from_slice(&data[start..end]);
        cursor = end;
    }
    let expected_adler = adler32_update(1, 0, &raw);
    let stored_adler =
        u32::from_be_bytes(data[cursor..cursor + 4].try_into().expect("Adler-32 bytes"));
    assert_eq!(stored_adler, (expected_adler.1 << 16) | expected_adler.0);
    assert_eq!(cursor + 4, data.len());
    assert_eq!(raw.len(), 2 * (1 + 3 * 3));
    assert_eq!(raw[0], 0);
    assert_eq!(raw[10], 0);
    assert_eq!(&raw[1..4], &[1, 2, 3]);
    assert_eq!(&raw[17..20], &[4, 5, 6]);
    let stored_crc = u32::from_be_bytes(
        png[type_pos + 4 + length..type_pos + 8 + length]
            .try_into()
            .expect("IDAT CRC"),
    );
    assert_eq!(stored_crc, crc32_parts(b"IDAT", data));
    assert_eq!(
        &png[png.len() - 12..],
        b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"
    );
}

#[test]
fn standalone_chart_png_records_chart_and_coordinate_metadata() {
    let chart = Chart::Histogram(Histogram {
        id: "xcp:rpm".into(),
        unit: "rpm".into(),
        bins: Vec::new(),
        total: 0,
        missing: 2,
    });
    let png = render_chart(&chart, Some(&CoordinateBasis::OriginalTime));
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.windows(10).any(|part| part == b"Coordinate"));
    assert!(
        png.windows("原始时标（各录制未重定零）".len())
            .any(|part| part == "原始时标（各录制未重定零）".as_bytes())
    );
    assert!(png.windows(6).any(|part| part == b"xcp:rp"));
    assert!(png.windows(3).any(|part| part == b"0/2"));
}
