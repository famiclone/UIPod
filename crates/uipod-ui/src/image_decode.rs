//! Memory-safe pure-Rust album-art decoder (`JPEG` via NEON-accelerated `zune-jpeg`,
//! `PNG` via `png`, and uncompressed `24/32-bit BMP`), replacing `stb_image` from `libprojectM`.

use std::io::Cursor;

use png::{ColorType, Transformations};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

const MAX_DIM: usize = 8192;

/// Canonical `Now Playing` album art dimensions (`256 x 256` tightly-packed `RGB24`).
pub const ALBUM_ART_DIM: usize = 256;
pub const ALBUM_ART_BYTES: usize = ALBUM_ART_DIM * ALBUM_ART_DIM * 3;

/// Resizes an arbitrary decoded `RGB24` image (`src_w x src_h`) into exact `256 x 256` `RGB24`
/// (`196,608` bytes, row stride `768`) using center-square crop + bilinear resampling.
pub fn resize_rgb24_to_256(src_w: u32, src_h: u32, src: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; ALBUM_ART_BYTES];
    let needed = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(3);
    if src_w == 0 || src_h == 0 || src.len() < needed {
        return out;
    }
    if src_w == ALBUM_ART_DIM as u32 && src_h == ALBUM_ART_DIM as u32 {
        out.copy_from_slice(&src[..ALBUM_ART_BYTES]);
        return out;
    }

    let side = src_w.min(src_h) as f32;
    let ox = (src_w as f32 - side) * 0.5;
    let oy = (src_h as f32 - side) * 0.5;

    for y in 0..ALBUM_ART_DIM {
        let fy = oy + ((y as f32 + 0.5) / ALBUM_ART_DIM as f32) * side - 0.5;
        let y0 = (fy.floor() as i32).clamp(0, src_h as i32 - 1) as usize;
        let y1 = (y0 + 1).min(src_h as usize - 1);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..ALBUM_ART_DIM {
            let fx = ox + ((x as f32 + 0.5) / ALBUM_ART_DIM as f32) * side - 0.5;
            let x0 = (fx.floor() as i32).clamp(0, src_w as i32 - 1) as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let tx = (fx - x0 as f32).clamp(0.0, 1.0);

            let i00 = (y0 * src_w as usize + x0) * 3;
            let i10 = (y0 * src_w as usize + x1) * 3;
            let i01 = (y1 * src_w as usize + x0) * 3;
            let i11 = (y1 * src_w as usize + x1) * 3;

            let dst = (y * ALBUM_ART_DIM + x) * 3;
            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - tx) + src[i10 + c] as f32 * tx;
                let bot = src[i01 + c] as f32 * (1.0 - tx) + src[i11 + c] as f32 * tx;
                out[dst + c] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Decodes in-memory `JPEG`, `PNG`, or `BMP` bytes and center-crops/resizes to exact
/// `256 x 256` `RGB24` (`196,608` bytes).
pub fn decode_image_rgb24_256(bytes: &[u8]) -> Option<Vec<u8>> {
    let (w, h, rgb) = decode_image_rgb24(bytes)?;
    Some(resize_rgb24_to_256(w, h, &rgb))
}

/// Decodes in-memory `JPEG`, `PNG`, or `BMP` bytes into tightly-packed `RGB24` (`width * height * 3`).
pub fn decode_image_rgb24(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 16 {
        return None;
    }

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png_rgb24(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        decode_jpeg_rgb24(bytes)
    } else if bytes.starts_with(b"BM") {
        decode_bmp_rgb24(bytes)
    } else {
        // Fallback: try JPEG first, then PNG (covers slightly non-standard headers)
        decode_jpeg_rgb24(bytes).or_else(|| decode_png_rgb24(bytes))
    }
}

fn decode_jpeg_rgb24(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(MAX_DIM)
        .set_max_height(MAX_DIM);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let pixels = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    if w == 0 || h == 0 || pixels.len() < w.checked_mul(h)?.checked_mul(3)? {
        return None;
    }
    Some((w as u32, h as u32, pixels))
}

fn decode_png_rgb24(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return None;
    }

    let buf_size = reader.output_buffer_size();
    let mut raw = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut raw).ok()?;
    let data = &raw[..frame.buffer_size()];
    let npx = w.checked_mul(h)?;

    match frame.color_type {
        ColorType::Rgb => {
            if data.len() < npx * 3 {
                return None;
            }
            raw.truncate(npx * 3);
            Some((w as u32, h as u32, raw))
        }
        ColorType::Rgba => {
            if data.len() < npx * 4 {
                return None;
            }
            let mut rgb = Vec::with_capacity(npx * 3);
            for px in data[..npx * 4].chunks_exact(4) {
                let a = px[3] as u32;
                rgb.push(((px[0] as u32 * a + 127) / 255) as u8);
                rgb.push(((px[1] as u32 * a + 127) / 255) as u8);
                rgb.push(((px[2] as u32 * a + 127) / 255) as u8);
            }
            Some((w as u32, h as u32, rgb))
        }
        ColorType::Grayscale => {
            if data.len() < npx {
                return None;
            }
            let mut rgb = Vec::with_capacity(npx * 3);
            for &g in &data[..npx] {
                rgb.extend_from_slice(&[g, g, g]);
            }
            Some((w as u32, h as u32, rgb))
        }
        ColorType::GrayscaleAlpha => {
            if data.len() < npx * 2 {
                return None;
            }
            let mut rgb = Vec::with_capacity(npx * 3);
            for ga in data[..npx * 2].chunks_exact(2) {
                let v = ((ga[0] as u32 * ga[1] as u32 + 127) / 255) as u8;
                rgb.extend_from_slice(&[v, v, v]);
            }
            Some((w as u32, h as u32, rgb))
        }
        ColorType::Indexed => None,
    }
}

fn decode_bmp_rgb24(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 54 {
        return None;
    }
    let data_off = u32::from_le_bytes(bytes[10..14].try_into().ok()?) as usize;
    let dib_size = u32::from_le_bytes(bytes[14..18].try_into().ok()?);
    if dib_size < 40 {
        return None;
    }
    let w_i32 = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let h_i32 = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().ok()?);
    let comp = u32::from_le_bytes(bytes[30..34].try_into().ok()?);
    if w_i32 <= 0 || h_i32 == 0 || (comp != 0 && comp != 3) || (bpp != 24 && bpp != 32) {
        return None;
    }

    let top_down = h_i32 < 0;
    let w = w_i32 as usize;
    let h = h_i32.unsigned_abs() as usize;
    if w > MAX_DIM || h > MAX_DIM {
        return None;
    }

    let bytes_pp = (bpp / 8) as usize;
    let row_stride = (w.checked_mul(bytes_pp)? + 3) & !3;
    let needed = data_off.checked_add(row_stride.checked_mul(h)?)?;
    if bytes.len() < needed {
        return None;
    }

    let mut out = vec![0u8; w * h * 3];
    for dst_y in 0..h {
        let src_y = if top_down { dst_y } else { h - 1 - dst_y };
        let src_row = &bytes[data_off + src_y * row_stride..];
        let dst_row = &mut out[dst_y * w * 3..(dst_y + 1) * w * 3];
        for x in 0..w {
            let b = src_row[x * bytes_pp];
            let g = src_row[x * bytes_pp + 1];
            let r = src_row[x * bytes_pp + 2];
            dst_row[x * 3] = r;
            dst_row[x * 3 + 1] = g;
            dst_row[x * 3 + 2] = b;
        }
    }
    Some((w as u32, h as u32, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_png_rgb_roundtrip() {
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 4, 4);
            enc.set_color(ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            let mut raw = [0u8; 4 * 4 * 3];
            for (i, slot) in raw.iter_mut().enumerate() {
                *slot = (i * 5) as u8;
            }
            wr.write_image_data(&raw).unwrap();
        }
        let (w, h, out) = decode_image_rgb24(&png_bytes).expect("PNG decode failed");
        assert_eq!((w, h), (4, 4));
        assert_eq!(out.len(), 48);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 5);
        assert_eq!(out[2], 10);
    }

    #[test]
    fn non_256_images_center_crop_and_resize_to_exact_256x256_rgb24() {
        // 1. Wide 400x200 PNG: left/right 100px bars are pure BLUE (0, 0, 255),
        //    center 200x200 square is pure RED (255, 0, 0).
        //    Center-square crop + bilinear resize MUST yield exact 256x256x3 = 196,608 bytes
        //    with ALL pixels RED (zero blue letterbox bars, zero 4x row-stride tiling!).
        let mut wide_png = Vec::new();
        {
            let (w, h) = (400usize, 200usize);
            let mut raw = vec![0u8; w * h * 3];
            for y in 0..h {
                for x in 0..w {
                    let off = (y * w + x) * 3;
                    if (100..300).contains(&x) {
                        raw[off] = 255;
                    } else {
                        raw[off + 2] = 255;
                    }
                }
            }
            let mut enc = png::Encoder::new(&mut wide_png, w as u32, h as u32);
            enc.set_color(ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&raw).unwrap();
        }

        let wide_256 = decode_image_rgb24_256(&wide_png).expect("wide PNG 256 decode");
        assert_eq!(wide_256.len(), ALBUM_ART_BYTES);
        assert_eq!(ALBUM_ART_BYTES, 196_608);
        // Check corners and center of 256x256 output: all inside the cropped red center square!
        for &(x, y) in &[(2usize, 2usize), (128, 128), (253, 253), (2, 253), (253, 2)] {
            let off = (y * 256 + x) * 3;
            assert!(
                wide_256[off] >= 250 && wide_256[off + 2] <= 5,
                "pixel ({x},{y}) expected red from center crop, got {:?}",
                &wide_256[off..off + 3]
            );
        }

        // 2. Small 128x128 RGBA PNG and large 600x600 RGB PNG both resize to exact 196,608 bytes
        for &(dim, color) in &[(128u32, ColorType::Rgba), (600u32, ColorType::Rgb)] {
            let mut bytes = Vec::new();
            let bpp = if color == ColorType::Rgba { 4 } else { 3 };
            let mut raw = vec![0u8; (dim as usize) * (dim as usize) * bpp];
            for px in raw.chunks_exact_mut(bpp) {
                px[0] = 40;
                px[1] = 180;
                px[2] = 90;
                if bpp == 4 {
                    px[3] = 255;
                }
            }
            {
                let mut enc = png::Encoder::new(&mut bytes, dim, dim);
                enc.set_color(color);
                enc.set_depth(png::BitDepth::Eight);
                let mut wr = enc.write_header().unwrap();
                wr.write_image_data(&raw).unwrap();
            }

            let out = decode_image_rgb24_256(&bytes).expect("resize to 256");
            assert_eq!(out.len(), 256 * 256 * 3);
            assert_eq!(&out[0..3], &[40, 180, 90]);
            assert_eq!(&out[out.len() - 3..], &[40, 180, 90]);
        }
    }
}
