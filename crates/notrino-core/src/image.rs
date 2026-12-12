use std::io::Cursor;

use base64::Engine;
use image::ImageDecoder;

use crate::pagebuf::PageBuf;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("bad frame: {0}")]
    BadFrame(String),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("png encode: {0}")]
    Encode(String),
}

/// Tightly packed RGBA8 rows. Full-screen frames live in OS-mapped pages (see `pagebuf`).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: PageBuf,
}

pub fn encode_png(f: &Frame) -> Result<PageBuf, ImageError> {
    let expected = (f.width as usize).checked_mul(f.height as usize).and_then(|n| n.checked_mul(4));
    if expected != Some(f.rgba.len()) {
        return Err(ImageError::BadFrame(format!("{}x{} needs {:?} bytes, got {}", f.width, f.height, expected, f.rgba.len())));
    }
    // Mapped pages reserved for the worst case (untouched ones cost nothing), and the streaming writer, which
    // compresses through a small fixed buffer: the one-shot path grows a whole-image Vec by realloc, and
    // macOS keeps those freed multi-MB blocks in the footprint.
    let mut out = PageBuf::with_capacity(f.rgba.len() + f.height as usize + (1 << 16));
    let err = |e: png::EncodingError| ImageError::Encode(e.to_string());
    {
        let mut enc = png::Encoder::new(&mut out, f.width, f.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.set_filter(png::Filter::Adaptive);
        let mut w = enc.write_header().map_err(err)?;
        let mut s = w.stream_writer_with_size(1 << 16).map_err(err)?;
        std::io::Write::write_all(&mut s, &f.rgba).map_err(|e| ImageError::Encode(e.to_string()))?;
        s.finish().map_err(err)?;
        w.finish().map_err(err)?;
    }
    Ok(out)
}

/// `data:image/png;base64,...` no wider than `max_w`; keeps the aspect ratio, never upscales.
pub fn thumbnail_data_url(png: &[u8], max_w: u32) -> Result<String, ImageError> {
    let dec = image::codecs::png::PngDecoder::new(Cursor::new(png))?;
    if dec.color_type() == image::ColorType::Rgba8 {
        // Our own screenshots: decode straight into mapped pages.
        let (w, h) = dec.dimensions();
        let mut buf = PageBuf::zeroed(dec.total_bytes() as usize);
        dec.read_image(&mut buf)?;
        return thumbnail_from_rgba(w, h, &buf, max_w);
    }
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.to_rgba8();
    let (w, h) = img.dimensions();
    thumbnail_from_rgba(w, h, &img, max_w)
}

/// Same as `thumbnail_data_url`, straight from an in-memory frame (no PNG decode, no full-size copy).
pub fn thumbnail_from_frame(f: &Frame, max_w: u32) -> Result<String, ImageError> {
    let expected = (f.width as usize).checked_mul(f.height as usize).and_then(|n| n.checked_mul(4));
    if expected != Some(f.rgba.len()) {
        return Err(ImageError::BadFrame(format!("{}x{} needs {:?} bytes, got {}", f.width, f.height, expected, f.rgba.len())));
    }
    thumbnail_from_rgba(f.width, f.height, &f.rgba, max_w)
}

/// Area-average downscale (each output pixel = mean of the source pixels mapping to it). Scratch memory is one
/// row of accumulators: a filter-based resize of a full screen needs a ~10 MB float buffer, which macOS keeps
/// in the footprint after it is freed.
fn box_downscale(src: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    let (w, h, tw, th) = (w as usize, h as usize, tw as usize, th as usize);
    let col: Vec<usize> = (0..w).map(|x| x * tw / w).collect();
    let mut out = Vec::with_capacity(tw * th * 4);
    let mut sum = vec![0u32; tw * 4];
    let mut n = vec![0u32; tw];
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1).min(h));
        sum.fill(0);
        n.fill(0);
        for y in y0..y1 {
            for (x, px) in src[y * w * 4..(y + 1) * w * 4].chunks_exact(4).enumerate() {
                let t = col[x];
                for c in 0..4 {
                    sum[t * 4 + c] += px[c] as u32;
                }
                n[t] += 1;
            }
        }
        for t in 0..tw {
            let k = n[t].max(1);
            out.extend((0..4).map(|c| ((sum[t * 4 + c] + k / 2) / k) as u8));
        }
    }
    out
}

fn thumbnail_from_rgba(w: u32, h: u32, rgba: &[u8], max_w: u32) -> Result<String, ImageError> {
    if (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) != Some(rgba.len()) {
        return Err(ImageError::BadFrame("buffer size".into()));
    }
    let (tw, th, raw): (u32, u32, Vec<u8>) = if w > max_w && max_w > 0 {
        let nh = ((h as u64 * max_w as u64 + w as u64 / 2) / w as u64).max(1) as u32;
        (max_w, nh, box_downscale(rgba, w, h, max_w, nh))
    } else {
        (w, h, rgba.to_vec())
    };
    let bytes = encode_png(&Frame { width: tw, height: th, rgba: raw.into() })?;
    Ok(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes[..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_roundtrip() {
        let rgba: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 7 + 3) as u8).collect();
        let f = Frame { width: 3, height: 2, rgba: rgba.clone().into() };
        let png = encode_png(&f).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!((img.width(), img.height()), (3, 2));
        assert_eq!(img.into_raw(), rgba);
    }

    fn dims(url: &str) -> (u32, u32) {
        let b64 = url.strip_prefix("data:image/png;base64,").expect("prefix");
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let i = image::load_from_memory(&bytes).unwrap();
        (i.width(), i.height())
    }

    #[test]
    fn thumbnail_scales_down_only() {
        let big = encode_png(&Frame { width: 1000, height: 500, rgba: vec![200; 1000 * 500 * 4].into() }).unwrap();
        assert_eq!(dims(&thumbnail_data_url(&big, 320).unwrap()), (320, 160));
        let small = encode_png(&Frame { width: 100, height: 50, rgba: vec![9; 100 * 50 * 4].into() }).unwrap();
        assert_eq!(dims(&thumbnail_data_url(&small, 320).unwrap()), (100, 50));
    }

    #[test]
    fn box_downscale_averages_each_block() {
        // 4x2 -> 2x1: left block {10,20,30,40} (mean 25), right block {100,100,100,101} (mean 100.25 -> 100).
        let px = |v: u8| [v, v, v, 255];
        let src: Vec<u8> = [10, 20, 100, 100, 30, 40, 100, 101].iter().flat_map(|&v| px(v)).collect();
        assert_eq!(box_downscale(&src, 4, 2, 2, 1), [px(25), px(100)].concat());
    }

    #[test]
    fn thumbnail_from_frame_matches_png_path() {
        let rgba: Vec<u8> = (0..900 * 500 * 4).map(|i| ((i * 31) ^ (i >> 7)) as u8).collect();
        let f = Frame { width: 900, height: 500, rgba: rgba.into() };
        let png = encode_png(&f).unwrap();
        assert_eq!(thumbnail_from_frame(&f, 320).unwrap(), thumbnail_data_url(&png, 320).unwrap());
    }

    #[test]
    fn encode_rejects_bad_length() {
        assert!(encode_png(&Frame { width: 2, height: 2, rgba: vec![0; 15].into() }).is_err());
        assert!(encode_png(&Frame { width: 2, height: 2, rgba: vec![0; 17].into() }).is_err());
    }
}
