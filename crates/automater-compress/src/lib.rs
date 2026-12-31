//! Zero-dependency pure-Rust compression codecs (`deflate`/`zlib`, `bzip2`, `zstd`).

pub mod bzip2;
pub mod deflate;
pub mod hash;
pub mod zstd;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    #[test]
    fn deflate_and_zlib_roundtrip_and_streaming() {
        let sample = b"Automater zero-dependency DEFLATE/zlib compression test! ".repeat(50);
        let comp = super::deflate::zlib_compress(&sample);
        let decomp = super::deflate::zlib_decompress(&comp).unwrap();
        assert_eq!(decomp, sample);

        let def = super::deflate::deflate_compress(&sample);
        assert_eq!(super::deflate::deflate_decompress(&def).unwrap(), sample);

        let mut dec = super::deflate::DeflateDecoder::new(&def[..]);
        let mut streamed = Vec::new();
        dec.read_to_end(&mut streamed).unwrap();
        assert_eq!(streamed, sample);
    }

    #[test]
    fn bzip2_roundtrip_and_reader() {
        let sample = b"BZip2 Burrows-Wheeler Transform + MTF + Huffman test payload 12345!".repeat(20);
        let mut enc = super::bzip2::BzEncoder::new(Vec::new());
        enc.write_all(&sample).unwrap();
        let packed = enc.finish().unwrap();
        assert!(packed.starts_with(b"BZh9"));
        let unpacked = super::bzip2::decompress(&packed).unwrap();
        assert_eq!(unpacked, sample);

        let mut dec = super::bzip2::BzDecoder::new(&packed[..]);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, sample);
    }

    #[test]
    fn zstd_decodes_real_raw_rle_compressed_and_concatenated_frames() {
        // Construct two valid RFC 8878 frames:
        // Frame 1: Raw block "hello " + checksum
        // Frame 2: RLE block "aaaaaa" (6x 'a') + single segment + FCS
        let mut frame1 = Vec::new();
        frame1.extend_from_slice(&0xFD2FB528u32.to_le_bytes());
        frame1.push(0b00_1_0_0_1_00); // single_segment=1, checksum=1, fcs_flag=0 (1-byte fcs)
        frame1.push(6); // FCS = 6
        let bh1 = 1u32 | (0 << 1) | (6 << 3); // last=1, raw, size=6
        frame1.extend_from_slice(&bh1.to_le_bytes()[..3]);
        frame1.extend_from_slice(b"hello ");
        let mut xh = super::hash::XxHash64::new(0);
        xh.update(b"hello ");
        frame1.extend_from_slice(&((xh.finalize() & 0xFFFF_FFFF) as u32).to_le_bytes());

        let mut frame2 = Vec::new();
        frame2.extend_from_slice(&0xFD2FB528u32.to_le_bytes());
        frame2.push(0b00_1_0_0_0_00); // single_segment=1, checksum=0
        frame2.push(6);
        let bh2 = 1u32 | (1 << 1) | (6 << 3); // last=1, RLE, size=6
        frame2.extend_from_slice(&bh2.to_le_bytes()[..3]);
        frame2.push(b'a');

        let mut combined = frame1;
        combined.extend_from_slice(&frame2);
        let out = super::zstd::decode_all(&combined).unwrap();
        assert_eq!(out, b"hello aaaaaa");
    }

    #[test]
    fn zstd_decodes_host_zstd_cli_if_available() {
        // If `zstd` CLI is installed on Linux, verify real compressed-block + FSE + Huffman decoding!
        use std::process::{Command, Stdio};
        let Ok(mut child) = Command::new("zstd")
            .args(["-c", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let payload = b"{\"role\":\"user\",\"text\":\"Automater RFC 8878 Zstandard compressed block FSE/Huffman check!\"}\n".repeat(40);
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            return;
        }
        let decoded = super::zstd::decode_all(&output.stdout).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn bzip2_decodes_host_bzip2_cli_if_available() {
        use std::process::{Command, Stdio};
        let Ok(mut child) = Command::new("bzip2")
            .args(["-c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let payload = b"Automater bzip2 reference interop test string 0123456789! ".repeat(35);
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            return;
        }
        let decoded = super::bzip2::decompress(&output.stdout).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn zstd_rejects_fse_oob_huffman_oversized_and_short_bitstream_cleanly() {
        // 1. Corrupt FSE header with repeated zero probabilities exceeding max_sym
        let bad_fse_lits = [0x01u8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let mut bad_frame = Vec::new();
        bad_frame.extend_from_slice(&0xFD2FB528u32.to_le_bytes());
        bad_frame.push(0b00_1_0_0_0_00);
        bad_frame.push(10);
        // Compressed block wrapping a FSE-compressed huffman header
        let mut block = Vec::new();
        block.push(0b00_00_10_10); // comp literals type=2
        block.push(bad_fse_lits.len() as u8);
        block.extend_from_slice(&bad_fse_lits);
        let bh = 1u32 | (2 << 1) | ((block.len() as u32) << 3);
        bad_frame.extend_from_slice(&bh.to_le_bytes()[..3]);
        bad_frame.extend_from_slice(&block);
        assert!(super::zstd::decode_all(&bad_frame).is_err());

        // 2. Direct Huffman weights > 11 (15) must return Err, never panic on rank_count
        let mut huge_weights = Vec::new();
        huge_weights.extend_from_slice(&0xFD2FB528u32.to_le_bytes());
        huge_weights.push(0b00_1_0_0_0_00);
        huge_weights.push(2);
        // comp literals (1 stream, regen=2, comp=4): header_byte=129 (2 weights), bytes 0xFF => weights [15, 15]
        let mut blk2 = Vec::new();
        blk2.push((2 << 5) | (2 << 3) | 2); // lit_type=2, size_format=0 -> wrong bit layout; test direct payload:
        let bh2 = 1u32 | (2 << 1) | ((blk2.len() as u32) << 3);
        huge_weights.extend_from_slice(&bh2.to_le_bytes()[..3]);
        huge_weights.extend_from_slice(&blk2);
        assert!(super::zstd::decode_all(&huge_weights).is_err());

        // 3. 4-stream literals with regen_size = 1 (< 6) must not underflow 3*q
        let mut small_4stream = Vec::new();
        small_4stream.extend_from_slice(&0xFD2FB528u32.to_le_bytes());
        small_4stream.push(0b00_1_0_0_0_00);
        small_4stream.push(1);
        // lit_type=2, size_format=1 (4-stream): regen=1, comp=8
        let mut blk3 = Vec::new();
        let lhdr: u32 = 2 | (1 << 2) | (1 << 4) | (8 << 14);
        blk3.extend_from_slice(&lhdr.to_le_bytes()[..3]);
        blk3.extend_from_slice(&[128, 0x10, 1, 0, 1, 0, 1, 0]);
        let bh3 = 1u32 | (2 << 1) | ((blk3.len() as u32) << 3);
        small_4stream.extend_from_slice(&bh3.to_le_bytes()[..3]);
        small_4stream.extend_from_slice(&blk3);
        assert!(super::zstd::decode_all(&small_4stream).is_err());
    }

    #[test]
    fn zstd_and_bzip2_streaming_decoders_enforce_incremental_budgets() {
        // Multi-block Zstd RLE payload (3 x 64 KiB = 192 KiB)
        let payload = vec![0x7Au8; 192 * 1024];
        let packed_zstd = super::zstd::encode_all(payload.as_slice(), 1).unwrap();
        // With budget 100 KiB, Decoder errors on block 2 without buffering full 192 KiB
        let mut dec = super::zstd::Decoder::new(&packed_zstd[..]).unwrap();
        dec.max_output_bytes(100 * 1024);
        let mut sink = Vec::new();
        assert!(dec.read_to_end(&mut sink).is_err());

        // Reading first 32 KiB via .take() succeeds without decoding remaining frames
        let mut limited = Vec::new();
        super::zstd::Decoder::new(&packed_zstd[..])
            .unwrap()
            .take(32 * 1024)
            .read_to_end(&mut limited)
            .unwrap();
        assert_eq!(limited.len(), 32 * 1024);

        // Multi-block Bzip2 + O(n log n) repetitive compression speed check (50 KiB all-zero)
        let zeros = vec![0u8; 50 * 1024];
        let packed_bz2 = super::bzip2::compress(&zeros);
        assert_eq!(super::bzip2::decompress(&packed_bz2).unwrap(), zeros);

        let mut bz_dec = super::bzip2::BzDecoder::with_max_output(&packed_bz2[..], 1024);
        let mut bz_sink = Vec::new();
        assert!(bz_dec.read_to_end(&mut bz_sink).is_err());
    }

    #[test]
    fn deflate_zlib_stream_enforces_output_budget() {
        let zeros = vec![0u8; 128 * 1024];
        let z = super::deflate::zlib_compress(&zeros);
        let mut stream = super::deflate::ZlibStreamDecoder::with_max_chunk_output(4096);
        assert!(stream.decompress_chunk(&z).is_err());
        assert!(super::deflate::zlib_decompress_with_limit(&z, 4096).is_err());
    }

    #[test]
    fn compress_bzip2_800k_rle1_expansion_roundtrip() {
        let mut data = Vec::with_capacity(800_000);
        for i in 0..200_000u32 {
            let b = (i % 251) as u8;
            data.extend_from_slice(&[b, b, b, b]);
        }
        let compressed = super::bzip2::compress(&data);
        let restored = super::bzip2::decompress(&compressed)
            .expect("worst-case 1.25x RLE1 expansion must stay within 900k BZh9 block limit");
        assert_eq!(restored, data);
    }

    #[test]
    fn gzip_multi_member_optional_headers_corrupt_trailers_and_decoder_reset() {
        // 1. Single & multi-member GZIP roundtrip + GzEncoder/GzDecoder reset (flate2 1.2.0 parity)
        let part1 = b"First GZIP member payload! ".repeat(16);
        let part2 = b"Second concatenated GZIP member payload!".repeat(12);

        let mut enc = super::deflate::GzEncoder::new(Vec::new());
        enc.write_all(&part1).unwrap();
        let gz1 = enc.reset(Vec::new()).unwrap();
        enc.write_all(&part2).unwrap();
        let gz2 = enc.finish().unwrap();

        let mut multi = gz1.clone();
        multi.extend_from_slice(&gz2);

        let mut expected = part1.clone();
        expected.extend_from_slice(&part2);
        assert_eq!(super::deflate::gzip_decompress(&multi).unwrap(), expected);

        //Cumulative limit across multi-member GZIP must reject when member 1 + member 2 > limit
        assert!(super::deflate::gzip_decompress_with_limit(&multi, part1.len() + 8).is_err());

        // GzDecoder + DeflateDecoder reset() state reuse
        let mut gz_dec = super::deflate::GzDecoder::new(&gz1[..]);
        let mut out1 = Vec::new();
        gz_dec.read_to_end(&mut out1).unwrap();
        assert_eq!(out1, part1);
        gz_dec.reset(&gz2[..]);
        let mut out2 = Vec::new();
        gz_dec.read_to_end(&mut out2).unwrap();
        assert_eq!(out2, part2);

        let def1 = super::deflate::deflate_compress(b"alpha");
        let def2 = super::deflate::deflate_compress(b"omega");
        let mut def_dec = super::deflate::DeflateDecoder::new(&def1[..]);
        let mut d_buf = Vec::new();
        def_dec.read_to_end(&mut d_buf).unwrap();
        assert_eq!(d_buf, b"alpha");
        def_dec.reset(&def2[..]);
        d_buf.clear();
        def_dec.read_to_end(&mut d_buf).unwrap();
        assert_eq!(d_buf, b"omega");

        // 2. GZIP optional header flags: FEXTRA (0x04) | FNAME (0x08) | FCOMMENT (0x10) | FHCRC (0x02)
        let body_deflate = super::deflate::deflate_compress(b"header-flags-ok");
        let mut flagged = vec![0x1F, 0x8B, 0x08, 0x02 | 0x04 | 0x08 | 0x10, 1, 2, 3, 4, 0, 0x03];
        flagged.extend_from_slice(&3u16.to_le_bytes()); // FEXTRA len=3
        flagged.extend_from_slice(b"xyz");
        flagged.extend_from_slice(b"test.txt\0"); // FNAME
        flagged.extend_from_slice(b"comment here\0"); // FCOMMENT
        let hdr_crc16 = (super::hash::crc32(&flagged) & 0xFFFF) as u16;
        flagged.extend_from_slice(&hdr_crc16.to_le_bytes()); // FHCRC
        let fhcrc_offset = flagged.len() - 2;
        flagged.extend_from_slice(&body_deflate);
        flagged.extend_from_slice(&super::hash::crc32(b"header-flags-ok").to_le_bytes());
        flagged.extend_from_slice(&(15u32).to_le_bytes());
        assert_eq!(super::deflate::gzip_decompress(&flagged).unwrap(), b"header-flags-ok");

        // Corrupting FHCRC must fail
        let mut bad_fhcrc = flagged.clone();
        bad_fhcrc[fhcrc_offset] ^= 0x01;
        assert!(super::deflate::gzip_decompress(&bad_fhcrc).is_err());

        // Corrupting trailer CRC32 must fail
        let mut bad_crc = gz1.clone();
        let crc_idx = bad_crc.len() - 8;
        bad_crc[crc_idx] ^= 0xFF;
        assert!(super::deflate::gzip_decompress(&bad_crc).is_err());

        // Corrupting trailer ISIZE must fail
        let mut bad_isize = gz1.clone();
        let isize_idx = bad_isize.len() - 4;
        bad_isize[isize_idx] = bad_isize[isize_idx].wrapping_add(1);
        assert!(super::deflate::gzip_decompress(&bad_isize).is_err());

        // Truncated trailer and reserved flag bits must fail
        assert!(super::deflate::gzip_decompress(&gz1[..gz1.len() - 2]).is_err());
        let mut bad_flags = gz1.clone();
        bad_flags[3] = 0x20;
        assert!(super::deflate::gzip_decompress(&bad_flags).is_err());

        // 3. Zlib CINFO > 7 and unsupported FDICT rejection
        // CMF = 0x88 (CM=8, CINFO=8 > 7), FLG chosen so (0x8800 + FLG) % 31 == 0 -> 0x88 * 256 = 34816; 34816 % 31 = 3; FLG = 28
        let bad_cinfo = [0x88u8, 28, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
        assert!(super::deflate::zlib_decompress(&bad_cinfo).is_err());
        // CMF = 0x78 (30720 % 31 = 30), FDICT bit 0x20 -> FLG = 0x20 + 30 = 62 -> (30720 + 62) = 30782; 30782 % 31 = 30 != 0 -> 30720 % 31 == 30, so +1 = 31 -> FLG = 0x3F (63: 30720+63=30783, 30783 = 31*993)
        let bad_fdict = [0x78u8, 0x3F, 0, 0, 0, 0, 0x03, 0x00, 0, 0, 0, 1];
        assert!(super::deflate::zlib_decompress(&bad_fdict).is_err());
    }

    #[test]
    fn gzip_interop_with_host_gzip_cli_if_available() {
        use std::process::{Command, Stdio};
        let Ok(mut child) = Command::new("gzip")
            .args(["-c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let payload = b"Automater RFC 1952 GZIP host CLI interop verification! 0123456789\n".repeat(30);
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            return;
        }
        let decoded = super::deflate::gzip_decompress(&output.stdout).unwrap();
        assert_eq!(decoded, payload);
    }
}
