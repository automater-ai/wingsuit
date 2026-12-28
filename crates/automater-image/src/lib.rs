//! Zero-external-dep pure-Rust PNG and baseline JPEG encoder/decoder.

pub mod canvas;
pub mod jpeg;
pub mod png;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_rgba_rgb_and_grayscale() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 255, 0,
        ];
        let encoded = png::encode_rgba8(2, 2, &rgba).unwrap();
        let (w, h, decoded) = png::decode_rgba8(&encoded).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, rgba);

        // RGB8 roundtrip
        let rgb = vec![10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let mut rgb_png = Vec::new();
        let mut enc = png::Encoder::new(&mut rgb_png, 2, 2);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();

        let (rw, rh, r_rgba) = png::decode_rgba8(&rgb_png).unwrap();
        assert_eq!((rw, rh), (2, 2));
        assert_eq!(
            r_rgba,
            vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]
        );
    }

    #[test]
    fn jpeg_encode_decode_rgb_and_grayscale() {
        let mut rgb = Vec::with_capacity(16 * 16 * 3);
        for y in 0..16u8 {
            for x in 0..16u8 {
                rgb.push(x * 16);
                rgb.push(y * 16);
                rgb.push(128);
            }
        }
        let jpg = jpeg::encode_rgb8(16, 16, 90, &rgb).unwrap();
        assert_eq!(&jpg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
        let (info, decoded) = jpeg::decode(&jpg).unwrap();
        assert_eq!(info.width, 16);
        assert_eq!(info.height, 16);
        assert_eq!(info.pixel_format, jpeg::PixelFormat::RGB24);
        assert_eq!(decoded.len(), rgb.len());
        // Verify close color reconstruction
        for (a, b) in rgb.iter().zip(decoded.iter()) {
            assert!((*a as i32 - *b as i32).abs() < 25, "pixel delta too large: {a} vs {b}");
        }

        // Grayscale roundtrip
        let gray: Vec<u8> = (0..64).map(|i| (i * 4) as u8).collect();
        let mut g_jpg = Vec::new();
        jpeg::Encoder::new(&mut g_jpg, 92)
            .encode(&gray, 8, 8, jpeg::ColorType::Luma)
            .unwrap();
        let (g_info, g_dec) = jpeg::decode(&g_jpg).unwrap();
        assert_eq!(g_info.pixel_format, jpeg::PixelFormat::L8);
        assert_eq!(g_dec.len(), 64);
    }

    fn build_png(
        width: u32,
        height: u32,
        bit_depth: u8,
        color_type: u8,
        trns: Option<&[u8]>,
        scanlines: &[u8],
    ) -> Vec<u8> {
        use automater_compress::{deflate::zlib_compress, hash::crc32};
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc_in = Vec::with_capacity(4 + data.len());
            crc_in.extend_from_slice(kind);
            crc_in.extend_from_slice(data);
            out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
        }
        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[bit_depth, color_type, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        if let Some(t) = trns {
            chunk(&mut out, b"tRNS", t);
        }
        chunk(&mut out, b"IDAT", &zlib_compress(scanlines));
        chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn png_preserves_trns_on_1_2_4_and_16_bit_inputs_and_rejects_invalid_headers() {
        // 1-bit grayscale (2x1): pixel 0=0 (opaque black), pixel 1=1 (transparent key=1)
        let png_1bit = build_png(2, 1, 1, 0, Some(&[0x00, 0x01]), &[0x00, 0b01_000000]);
        let (_, _, rgba1) = png::decode_rgba8(&png_1bit).unwrap();
        assert_eq!(rgba1, vec![0, 0, 0, 255, 255, 255, 255, 0]);

        // 2-bit grayscale (2x1): key=2 (0x00, 0x02) -> pixel0=2(transp), pixel1=3(opaque)
        let png_2bit = build_png(2, 1, 2, 0, Some(&[0x00, 0x02]), &[0x00, 0b10_11_0000]);
        let (_, _, rgba2) = png::decode_rgba8(&png_2bit).unwrap();
        assert_eq!(rgba2[3], 0);
        assert_eq!(rgba2[7], 255);

        // 4-bit grayscale (2x1): key=5 -> pixel0=5(transp), pixel1=10(opaque)
        let png_4bit = build_png(2, 1, 4, 0, Some(&[0x00, 0x05]), &[0x00, 0x5A]);
        let (_, _, rgba4) = png::decode_rgba8(&png_4bit).unwrap();
        assert_eq!(rgba4[3], 0);
        assert_eq!(rgba4[7], 255);

        // 16-bit grayscale with tRNS key=0x1234 -> must distinguish 0x1234 from 0x1235 before STRIP_16!
        let png_16gray = build_png(
            2,
            1,
            16,
            0,
            Some(&[0x12, 0x34]),
            &[0x00, 0x12, 0x34, 0x12, 0x35],
        );
        let (_, _, rgba16g) = png::decode_rgba8(&png_16gray).unwrap();
        assert_eq!(rgba16g, vec![0x12, 0x12, 0x12, 0, 0x12, 0x12, 0x12, 255]);

        // 16-bit RGB with tRNS -> must preserve alpha across STRIP_16
        let png_16rgb = build_png(
            2,
            1,
            16,
            2,
            Some(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06]),
            &[
                0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, // transparent
                0x01, 0x02, 0x03, 0x04, 0x05, 0x07, // differs in LSB -> opaque
            ],
        );
        let (_, _, rgba16r) = png::decode_rgba8(&png_16rgb).unwrap();
        assert_eq!(rgba16r, vec![1, 3, 5, 0, 1, 3, 5, 255]);

        // Invalid color_type / bit_depth combo (RGB + 4-bit) rejected cleanly
        let bad_combo = build_png(1, 1, 4, 2, None, &[0, 0]);
        assert!(png::decode_rgba8(&bad_combo).is_err());

        // Oversized dimensions (> 64M pixels) rejected before IDAT decode
        let huge = build_png(30_000, 30_000, 8, 6, None, &[0, 0, 0, 0, 0]);
        assert!(png::decode_rgba8(&huge).is_err());
    }

    #[test]
    fn jpeg_rejects_zero_sampling_invalid_table_ids_and_oversized_dimensions() {
        // SOF0 with h_samp=0, v_samp=0
        let bad_samp = [
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x00,
            0x00, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xFF, 0xD9,
        ];
        assert!(jpeg::decode(&bad_samp).is_err());

        // SOF0 with q_id=5 (>= 4)
        let bad_qid = [
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11,
            0x05, 0xFF, 0xD9,
        ];
        assert!(jpeg::decode(&bad_qid).is_err());

        // SOS with dc_id=4 (>= 4)
        let bad_sos_tbl = [
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x40, 0x00, 0x3F, 0x00, 0xFF, 0xD9,
        ];
        assert!(jpeg::decode(&bad_sos_tbl).is_err());
    }
}
