//! The parts of a screenshot that changed since the screen the model was last shown, on the grid the model reads
//! pictures in, each cut out as a picture of its own (the planner's delta frames); the screen as an agent sends it in
//! squares, put back together (Canvas); a glance at a screen, to tell whether it came back to where it was; and a
//! picture shrunk, or a part of it enlarged, for the model. The port of Python's kalino/base/frames.py, without numpy
//! and Pillow: a picture is the agent crate's Frame (four bytes a pixel, BGRA, alpha always 255 here), written as the
//! agents write theirs (its picture module: PNG fast, JPEG at quality 95 with no chroma subsampling), and resized by
//! Pillow's own two-pass convolution, ported to the bit, so a picture resized here has the pixels Python's had.
//!
//! Qwen's vision encoder turns each 32x32 square of a picture into one token, so a whole 1920x1080 screenshot costs
//! about 2040 tokens of prefill at every step, though an action usually changes a small part of the screen. A delta
//! frame sends the changed parts alone, each with a margin of one square around it and cut no smaller than the
//! processor's least picture (256x256 pixels; a smaller one would be enlarged), and the model reads them against the
//! screen it was last shown. When the parts cover more than a given share of the screen, the whole picture goes.
//!
//! A square has changed when any of its pixels differs at all. The screen the model was last shown is kept as the
//! pixels it was sent: the whole picture as decoded, the parts cut losslessly (PNG) from the same. A part of the
//! screen that stayed as it was reads back the same, for a PNG, and for a JPEG as the agent writes it (no chroma
//! subsampling, so every 8x8 block is coded on its own and the same block decodes to the same pixels).

use crate::protocol::{Json, Observation};
use crate::py;
use kalino_agent_core::frame::Frame;
use kalino_agent_core::{picture, wire};
use serde_json::Value;
use std::path::Path;

/// The square of pixels one token covers (16-pixel patches, merged 2x2): the agent crate's.
pub use kalino_agent_core::frame::TILE;
/// The processor enlarges a picture of fewer than 256x256 pixels: no part is cut smaller.
pub const MIN_SIDE: usize = 256;
/// A change scattered over more parts than this goes as the whole picture.
pub const MOST_PARTS: usize = 6;
/// A glance at the screen: its picture shrunk this many times each way, in grey.
pub const GLANCE: usize = 8;
/// A glance's pixel differs when its grey moved by more than this.
pub const GLANCE_DIFF: u8 = 24;
/// Two glances show the same screen when fewer than this share of their pixels differ.
pub const GLANCE_SAME: f64 = 0.001;

/// A box in a picture's pixels, or in squares: left, top, right, bottom (right and bottom exclusive).
pub type Bounds = (usize, usize, usize, usize);

/// An observation's picture as a data URL, its type told by the file's suffix (.jpg for JPEG, else PNG).
pub fn data_url(obs: &Observation) -> Result<String, String> {
    if obs.image.is_empty() {
        return Err(format!("observation {} carries no screen picture", obs.obs_id));
    }
    let path = Path::new(&obs.image);
    let suffix = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let kind = if suffix == "jpg" || suffix == "jpeg" { "jpeg" } else { "png" };
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", obs.image))?;
    Ok(format!("data:image/{kind};base64,{}", wire::base64(&bytes)))
}

/// Width and height of a PNG or a JPEG, from its header.
pub fn picture_size(data: &[u8]) -> Result<(u32, u32), String> {
    let be = |b: &[u8]| b.iter().fold(0u32, |n, &x| n << 8 | x as u32);
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return data.get(16..24).map(|d| (be(&d[..4]), be(&d[4..]))).ok_or_else(|| "a PNG cut short".into());
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                return Err("a JPEG without its frame header".into());
            }
            let (marker, length) = (data[i + 1], be(&data[i + 2..i + 4]) as usize);
            if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {     // a start of frame
                return Ok((be(&data[i + 7..i + 9]), be(&data[i + 5..i + 7])));
            }
            i += 2 + length;
        }
    }
    Err("neither a PNG nor a JPEG".into())
}

/// A changed part of the screen: where it is, and the part as a PNG data URL.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub r#box: Bounds,
    pub url: String,
}

/// The bytes a data URL holds, as Python's base64.b64decode reads what follows its comma: characters outside the
/// alphabet are passed over.
pub fn bytes_of(url: &str) -> Vec<u8> {
    let text = url.split_once(',').map_or("", |(_, b)| b);
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// A picture with these pixels, `channels` bytes each (RGB, RGBA, grey or grey and alpha), as a Frame.
fn frame_of(width: usize, height: usize, pixels: &[u8], channels: usize) -> Result<Frame, String> {
    if width == 0 || height == 0 || pixels.len() < width * height * channels {
        return Err(format!("a picture of {width}x{height} without its pixels"));
    }
    let mut out = Vec::with_capacity(width * height * 4);
    for p in pixels[..width * height * channels].chunks_exact(channels) {
        let (r, g, b) = if channels >= 3 { (p[0], p[1], p[2]) } else { (p[0], p[0], p[0]) };
        out.extend_from_slice(&[b, g, r, 255]);
    }
    Frame::new(width, height, out)
}

/// A picture's bytes (PNG, WebP, JPEG) as a Frame: Pillow's convert("RGB"), its alpha, if any, dropped.
pub fn decode(data: &[u8]) -> Result<Frame, String> {
    match picture::format_of(data) {
        "jpeg" => {
            let (w, h, rgb) = jpeg(data, zune_core::colorspace::ColorSpace::RGB, None)?;
            frame_of(w, h, &rgb, 3)
        }
        "webp" => {
            let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(data)).map_err(|e| format!("WebP: {e}"))?;
            let (w, h) = d.dimensions();
            let mut buf = vec![0; d.output_buffer_size().ok_or("a WebP too big")?];
            d.read_image(&mut buf).map_err(|e| format!("WebP: {e}"))?;
            frame_of(w as usize, h as usize, &buf, if d.has_alpha() { 4 } else { 3 })
        }
        _ => {
            let mut d = png::Decoder::new(std::io::Cursor::new(data));
            d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = d.read_info().map_err(|e| format!("PNG: {e}"))?;
            let mut buf = vec![0; r.output_buffer_size().ok_or("a PNG too big")?];
            let info = r.next_frame(&mut buf).map_err(|e| format!("PNG: {e}"))?;
            frame_of(info.width as usize, info.height as usize, &buf, info.color_type.samples())
        }
    }
}

/// A JPEG's pixels in a colour space, at a scale (as Pillow's draft decodes one smaller), with their size.
fn jpeg(data: &[u8], space: zune_core::colorspace::ColorSpace, scale: Option<zune_core::options::JpegScale>)
    -> Result<(usize, usize, Vec<u8>), String> {
    let options = zune_core::options::DecoderOptions::default().jpeg_set_out_colorspace(space).jpeg_set_scale(scale);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(data), options);
    let pixels = d.decode().map_err(|e| format!("JPEG: {e:?}"))?;
    let (w, h) = d.output_dimensions().ok_or("a JPEG without its size")?;
    Ok((w, h, pixels))
}

/// A data URL's picture as a Frame.
pub fn pixels_of(url: &str) -> Result<Frame, String> {
    decode(&bytes_of(url))
}

/// A grey picture, a byte a pixel: a glance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grey {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// A screen picture (a data URL, or the path of its file) shrunk GLANCE times each way, in grey: enough to tell
/// whether the screen came back to where it was. A JPEG decodes straight at that size, as Pillow's draft decodes it
/// (the eighth-size inverse transform, from the brightness alone); any other picture goes grey as Pillow turns RGB
/// to L and is shrunk as Pillow shrinks it (bicubic).
pub fn glance(picture: &str) -> Result<Grey, String> {
    let raw = if picture.starts_with("data:") {
        bytes_of(picture)
    } else {
        std::fs::read(picture).map_err(|e| format!("{picture}: {e}"))?
    };
    let grey = if picture::format_of(&raw) == "jpeg" {
        let (w, h) = picture_size(&raw).map(|(w, h)| (w as usize, h as usize))?;
        let want = ((w / GLANCE).max(1), (h / GLANCE).max(1));
        let draft = [(8, zune_core::options::JpegScale::Eighth), (4, zune_core::options::JpegScale::Quarter),
            (2, zune_core::options::JpegScale::Half)];
        let scale = draft.into_iter().find(|(n, _)| (w / want.0).min(h / want.1) >= *n).map(|(_, s)| s);
        let (sw, sh, pixels) = jpeg(&raw, zune_core::colorspace::ColorSpace::Luma, scale)?;
        resize(&Grey { width: sw, height: sh, pixels }.try_into()?, want.0, want.1, Filter::Bicubic)?.into()
    } else {
        let f = decode(&raw)?;
        let grey = Grey { width: f.width, height: f.height, pixels: f.pixels.chunks_exact(4).map(luma).collect() };
        resize(&grey.try_into()?, (f.width / GLANCE).max(1), (f.height / GLANCE).max(1), Filter::Bicubic)?.into()
    };
    Ok(grey)
}

/// A BGRA pixel's grey, as Pillow's convert("L") weighs red, green and blue (ITU-R 601-2, in sixteen bits).
fn luma(p: &[u8]) -> u8 {
    ((p[2] as u32 * 19595 + p[1] as u32 * 38470 + p[0] as u32 * 7471 + 0x8000) >> 16) as u8
}

/// Whether two glances show the same screen: a blinking caret or the clock's digits do not tell them apart, a tile
/// moved in a game or a menu opened does. Unknown (None) counts as the same.
pub fn same_screen(a: Option<&Grey>, b: Option<&Grey>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return true };
    if (a.width, a.height) != (b.width, b.height) {
        return false;
    }
    let moved = a.pixels.iter().zip(&b.pixels).filter(|(x, y)| x.abs_diff(**y) > GLANCE_DIFF).count();
    (moved as f64 / a.pixels.len().max(1) as f64) < GLANCE_SAME
}

/// A picture as a PNG: lossless, quick to write.
pub fn png_bytes(pixels: &Frame) -> Result<Vec<u8>, String> {
    picture::png(pixels)
}

/// A picture as a JPEG the way the agents write theirs: quality 95, no chroma subsampling.
pub fn jpeg_bytes(pixels: &Frame) -> Result<Vec<u8>, String> {
    picture::jpeg(pixels)
}

/// A picture as a PNG data URL: lossless, so the part shows exactly the pixels it was cut from.
pub fn png_url(pixels: &Frame) -> Result<String, String> {
    Ok(format!("data:image/png;base64,{}", wire::base64(&png_bytes(pixels)?)))
}

fn jpeg_url(pixels: &Frame) -> Result<String, String> {
    Ok(format!("data:image/jpeg;base64,{}", wire::base64(&jpeg_bytes(pixels)?)))
}

/// A picture (data URL) shrunk to `width` pixels wide as a JPEG data URL, resampled as Qwen's processor does (Pillow's
/// bicubic) and written as the agent writes its JPEGs; the same picture in gives the same bytes out. A picture no
/// wider than `width` comes back as it is.
pub fn shrunk(url: &str, width: usize) -> Result<String, String> {
    let raw = bytes_of(url);
    let w = match picture_size(&raw) {
        Ok((w, _)) => w as usize,
        Err(_) => decode(&raw)?.width,
    };
    if w <= width {
        return Ok(url.to_string());
    }
    let f = decode(&raw)?;
    // At least a row: a picture far wider than high rounds to none, which Pillow refuses (Python's raises).
    let height = ((f.height as f64 * width as f64 / f.width as f64).round_ties_even() as usize).max(1);
    jpeg_url(&resize(&f, width, height, Filter::Bicubic)?)
}

/// Part of a picture (data URL; `area`: left, top, right, bottom in its pixels, black where it runs past the picture)
/// as a JPEG data URL, resized until its longer side is `side` pixels, or `most` times its own size when that comes
/// first (Pillow's Lanczos).
pub fn enlarged(url: &str, area: (i64, i64, i64, i64), side: usize, most: f64) -> Result<String, String> {
    let part = crop(&pixels_of(url)?, area)?;
    let (w, h) = (part.width as f64, part.height as f64);
    let k = (side as f64 / w.max(h)).min(most);
    if k == 1.0 {
        return jpeg_url(&part);
    }
    let size = |n: f64| ((n * k).round_ties_even() as usize).max(1);
    jpeg_url(&resize(&part, size(w), size(h), Filter::Lanczos)?)
}

/// The pixels a box covers, black where it runs past the picture: Pillow's crop.
pub fn crop(f: &Frame, (l, t, r, b): (i64, i64, i64, i64)) -> Result<Frame, String> {
    if r <= l || b <= t {
        return Err(format!("an empty box ({l}, {t}, {r}, {b})"));
    }
    let (w, h) = ((r - l) as usize, (b - t) as usize);
    let mut out = vec![0u8; w * h * 4];
    out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    let (x0, x1) = (l.max(0), r.min(f.width as i64));
    for y in t.max(0)..b.min(f.height as i64) {
        if x0 < x1 {
            let src = &f.row(y as usize)[x0 as usize * 4..x1 as usize * 4];
            let at = ((y - t) as usize * w + (x0 - l) as usize) * 4;
            out[at..at + src.len()].copy_from_slice(src);
        }
    }
    Frame::new(w, h, out)
}

/// Which squares differ, a grid of them row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grid {
    pub columns: usize,
    pub rows: usize,
    pub cells: Vec<bool>,
}

impl Grid {
    pub fn at(&self, x: usize, y: usize) -> bool {
        self.cells[y * self.columns + x]
    }

    pub fn count(&self) -> usize {
        self.cells.iter().filter(|c| **c).count()
    }
}

/// Which squares differ in any pixel, as a grid; a partial last row or column counts as a square. The pictures are
/// the same size.
pub fn changed(before: &Frame, after: &Frame) -> Grid {
    let (columns, rows) = kalino_agent_core::frame::tile_grid(after.width, after.height);
    if (before.width, before.height) != (after.width, after.height) {
        return Grid { columns, rows, cells: vec![true; columns * rows] };
    }
    let mut cells = vec![false; columns * rows];
    for y in 0..after.height {
        let (a, b) = (before.row(y), after.row(y));
        if a == b {
            continue;
        }
        for x in 0..columns {
            let (x0, x1) = (x * TILE * 4, ((x + 1) * TILE).min(after.width) * 4);
            if a[x0..x1] != b[x0..x1] {
                cells[y / TILE * columns + x] = true;
            }
        }
    }
    Grid { columns, rows, cells }
}

/// Bytes holding several pictures one after another, cut apart by their lengths (one picture: no lengths).
fn cut<'a>(data: &'a [u8], parts: &[usize]) -> Result<Vec<&'a [u8]>, String> {
    if parts.is_empty() {
        return Ok(vec![data]);
    }
    let total: usize = parts.iter().sum();
    if total != data.len() {
        return Err(format!("parts add up to {total} bytes, {} came", data.len()));
    }
    let mut at = 0;
    Ok(parts.iter().map(|n| {
        at += n;
        &data[at - n..at]
    }).collect())
}

/// The screen as an agent last sent it in squares (the Mac agent's /observe?tiles=1), kept whole and padded to whole
/// squares, so the squares that changed since can be put back in. `frame` names that picture to the agent, the base
/// for the next (0: none yet, which gets every square).
#[derive(Clone, Default)]
pub struct Canvas {
    pub frame: i64,
    pixels: Option<Frame>,
    size: (usize, usize),
}

impl Canvas {
    pub fn new() -> Canvas {
        Canvas::default()
    }

    /// The picture an answer in squares makes: its squares (`strip`, a picture of them side by side, as many to a
    /// row as the picture has columns) put into the picture before. The answer's "tiles" lists them row by row
    /// ("all": every one), "size" is the picture's [width, height], "frame" its name; "parts", when there, the lengths
    /// of the bands across the strip that its bytes hold one after another.
    pub fn put(&mut self, answer: &Json, strip: &[u8]) -> Result<Frame, String> {
        let made = self.put_in(answer, strip);
        if made.is_err() {
            self.frame = 0;                      // the next answer brings every square, not squares for the one that failed
        }
        made
    }

    /// put, the canvas changed only once all of the answer has been read: a strip cut short on its way, or one that
    /// is not the squares it says, leaves the picture as it was (Python's has made it black for an answer of every
    /// square by then, and the squares after go onto black).
    fn put_in(&mut self, answer: &Json, strip: &[u8]) -> Result<Frame, String> {
        let size = answer.get("size").and_then(Value::as_array).map(|s| s.iter().map(Value::as_u64).collect::<Vec<_>>());
        let Some([Some(w), Some(h)]) = size.as_deref() else { return Err("an answer without the picture's size".into()) };
        let (w, h) = (*w as usize, *h as usize);
        if w == 0 || h == 0 {
            return Err(format!("a picture of no size ({w} by {h})"));      // a Frame has pixels, or it is none
        }
        let (gw, gh) = kalino_agent_core::frame::tile_grid(w, h);
        let (all, tiles): (bool, Vec<usize>) = match answer.get("tiles") {
            Some(Value::String(all)) if all == "all" => (true, (0..gw * gh).collect()),
            Some(Value::Array(t)) => {
                let base = answer.get("base").map_or(Ok(self.frame), py::int_of)?;
                let held = self.pixels.as_ref().map(|p| (p.width, p.height));
                if held != Some((gw * TILE, gh * TILE)) || base != self.frame {
                    return Err("squares came for a picture this canvas does not hold".into());
                }
                (false, t.iter().map(|i| i.as_u64().map(|i| i as usize).filter(|i| *i < gw * gh)).collect::<Option<_>>()
                    .ok_or("squares that are not the picture's")?)
            }
            _ => return Err("an answer without its squares".into()),
        };
        let frame = answer.get("frame").map_or(Err("an answer without its frame".to_string()), py::int_of)?;
        let mut bands = Vec::new();
        let mut cols = 0;
        if !tiles.is_empty() {
            let parts: Vec<usize> = match answer.get("parts") {
                Some(Value::Array(p)) => p.iter().map(|n| n.as_u64().map(|n| n as usize)).collect::<Option<_>>()
                    .ok_or("parts that are not lengths")?,
                _ => Vec::new(),
            };
            bands = cut(strip, &parts)?.into_iter().map(decode).collect::<Result<Vec<_>, _>>()?;
            let width = bands[0].width;
            if bands.iter().any(|b| b.width != width || b.height % TILE != 0) || width % TILE != 0 || width == 0 {
                return Err("a strip that is not whole squares".into());
            }
            cols = width / TILE;
            let squares = bands.iter().map(|b| b.height / TILE).sum::<usize>() * cols;
            if squares < tiles.len() {
                return Err(format!("{} squares came for {} places", squares, tiles.len()));
            }
        }
        if all {
            self.pixels = Some(Frame::new(gw * TILE, gh * TILE, blank(gw * TILE * gh * TILE))?);
        }
        if !tiles.is_empty() {
            let canvas = self.pixels.as_mut().expect("held, or made just now");
            let row = gw * TILE * 4;
            let mut k = 0;
            for band in &bands {
                for r in 0..band.height / TILE {
                    for c in 0..cols {
                        let Some(&t) = tiles.get(k) else { break };
                        k += 1;
                        let (dx, dy) = (t % gw * TILE * 4, t / gw * TILE);
                        for y in 0..TILE {
                            let src = &band.row(r * TILE + y)[c * TILE * 4..(c + 1) * TILE * 4];
                            let at = (dy + y) * row + dx;
                            canvas.pixels[at..at + TILE * 4].copy_from_slice(src);
                        }
                    }
                }
            }
        }
        self.frame = frame;
        self.size = (w, h);
        Ok(self.pixels())
    }

    /// The picture as it now stands (a copy).
    pub fn pixels(&self) -> Frame {
        match &self.pixels {
            Some(p) => crop(p, (0, 0, self.size.0 as i64, self.size.1 as i64)).unwrap_or_else(|_| p.clone()),
            None => Frame { width: 1, height: 1, pixels: blank(1) },
        }
    }
}

/// Black pixels.
fn blank(n: usize) -> Vec<u8> {
    [0, 0, 0, 255].repeat(n)
}

/// Boxes in squares around the changed squares with a margin of one: squares whose margins meet share a box.
fn groups(grid: &Grid) -> Vec<Bounds> {
    let (gw, gh) = (grid.columns, grid.rows);
    let around = |x: usize, y: usize| {
        let (xs, ys) = (x.saturating_sub(1)..(x + 2).min(gw), y.saturating_sub(1)..(y + 2).min(gh));
        ys.flat_map(move |ny| xs.clone().map(move |nx| (nx, ny)))
    };
    let mut grown = vec![false; gw * gh];
    for y in 0..gh {
        for x in 0..gw {
            if grid.at(x, y) {
                around(x, y).for_each(|(nx, ny)| grown[ny * gw + nx] = true);
            }
        }
    }
    let mut seen = vec![false; gw * gh];
    let mut out = Vec::new();
    for y0 in 0..gh {
        for x0 in 0..gw {
            if !grown[y0 * gw + x0] || seen[y0 * gw + x0] {
                continue;
            }
            seen[y0 * gw + x0] = true;
            let (mut stack, mut b) = (vec![(x0, y0)], (x0, y0, x0 + 1, y0 + 1));
            while let Some((x, y)) = stack.pop() {
                b = (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1));
                for (nx, ny) in around(x, y) {
                    if grown[ny * gw + nx] && !seen[ny * gw + nx] {
                        seen[ny * gw + nx] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            out.push(b);
        }
    }
    out
}

/// The span [lo, hi) grown evenly to at least `least` pixels, in whole squares, kept within [0, limit).
fn widen(mut lo: usize, mut hi: usize, least: usize, limit: usize) -> (usize, usize) {
    while hi - lo < least && (lo > 0 || hi < limit) {
        (lo, hi) = (lo.saturating_sub(TILE), (hi + TILE).min(limit));
    }
    (lo, hi)
}

/// Pixel boxes around the changed squares: each group with its margin, grown to at least MIN_SIDE a side within the
/// picture, and boxes that then overlap joined into one.
pub fn boxes(grid: &Grid, width: usize, height: usize) -> Vec<Bounds> {
    let mut found: Vec<Bounds> = groups(grid).into_iter().map(|(l, t, r, b)| {
        let (x0, x1) = widen(l * TILE, (r * TILE).min(width), MIN_SIDE, width);
        let (y0, y1) = widen(t * TILE, (b * TILE).min(height), MIN_SIDE, height);
        (x0, y0, x1, y1)
    }).collect();
    'joining: loop {
        for i in 0..found.len() {
            for j in i + 1..found.len() {
                let (a, c) = (found[i], found[j]);
                if a.0 < c.2 && c.0 < a.2 && a.1 < c.3 && c.1 < a.3 {
                    found[i] = (a.0.min(c.0), a.1.min(c.1), a.2.max(c.2), a.3.max(c.3));
                    found.remove(j);
                    continue 'joining;
                }
            }
        }
        break;
    }
    found.sort_by_key(|b| (b.1, b.0));
    found
}

/// The parts of `after` that differ from `before`, each a picture of its own; none when nothing changed. None at all
/// when the whole picture should go: no picture before, a different size, more than MOST_PARTS parts, or parts
/// covering more than `most` of the screen.
pub fn changed_parts(before: Option<&Frame>, after: &Frame, most: f64) -> Result<Option<Vec<Part>>, String> {
    let Some(before) = before.filter(|b| (b.width, b.height) == (after.width, after.height)) else { return Ok(None) };
    let (w, h) = (after.width, after.height);
    let grid = changed(before, after);
    let screen = most * w as f64 * h as f64;
    if (grid.count() * TILE * TILE) as f64 > screen {
        return Ok(None);                    // the squares alone cover too much: no need to cut
    }
    let found = boxes(&grid, w, h);
    if found.len() > MOST_PARTS || found.iter().map(|(l, t, r, b)| (r - l) * (b - t)).sum::<usize>() as f64 > screen {
        return Ok(None);
    }
    found.into_iter().map(|b| {
        let part = crop(after, (b.0 as i64, b.1 as i64, b.2 as i64, b.3 as i64))?;
        Ok(Part { r#box: b, url: png_url(&part)? })
    }).collect::<Result<Vec<_>, String>>().map(Some)
}

// ------------------------------------------------------------------ resizing

/// Pillow's resampling filters the core uses, with their support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Bicubic,
    Lanczos,
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Filter::Bicubic => 2.0,
            Filter::Lanczos => 3.0,
        }
    }

    /// The filter at `x`, written as Pillow's Resample.c writes it, operation for operation.
    fn at(self, x: f64) -> f64 {
        let sinc = |x: f64| if x == 0.0 { 1.0 } else { (x * std::f64::consts::PI).sin() / (x * std::f64::consts::PI) };
        match self {
            Filter::Bicubic => {
                let (a, x) = (-0.5, x.abs());
                if x < 1.0 {
                    ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0
                } else if x < 2.0 {
                    (((x - 5.0) * x + 8.0) * x - 4.0) * a
                } else {
                    0.0
                }
            }
            Filter::Lanczos => {
                if (-3.0..3.0).contains(&x) {
                    sinc(x) * sinc(x / 3.0)
                } else {
                    0.0
                }
            }
        }
    }
}

/// Bits after the point of Pillow's fixed-point coefficients: 8 for the result, 2 for a sum past 1 or below 0.
const PRECISION_BITS: u32 = 32 - 8 - 2;

/// For each pixel out, the first pixel in it reads and its coefficients in fixed point (Pillow's precompute_coeffs
/// and normalize_coeffs_8bpc).
fn coefficients(size_in: usize, size_out: usize, filter: Filter) -> Vec<(usize, Vec<i32>)> {
    let scale = size_in as f64 / size_out as f64;
    let filterscale = if scale < 1.0 { 1.0 } else { scale };
    let support = filter.support() * filterscale;
    (0..size_out).map(|xx| {
        let center = (xx as f64 + 0.5) * scale;
        let ss = 1.0 / filterscale;
        let xmin = ((center - support + 0.5) as i64).max(0);
        let xmax = ((center + support + 0.5) as i64).min(size_in as i64);
        let weights: Vec<f64> = (0..(xmax - xmin).max(0)).map(|x| filter.at(((x + xmin) as f64 - center + 0.5) * ss))
            .collect();
        let ww: f64 = weights.iter().sum();
        let fixed = weights.iter().map(|w| {
            let k = if ww != 0.0 { w / ww } else { *w };
            let k = k * (1u32 << PRECISION_BITS) as f64;
            (if k < 0.0 { -0.5 + k } else { 0.5 + k }) as i32
        }).collect();
        (xmin as usize, fixed)
    }).collect()
}

/// A fixed-point sum as a byte.
fn clip8(v: i32) -> u8 {
    (v >> PRECISION_BITS).clamp(0, 255) as u8
}

/// A picture resized as Pillow resizes it: across first (the rows the second pass reads), then down; each pass only
/// when that side changes. A size with no pixels is Pillow's ValueError, in its words.
pub fn resize(f: &Frame, width: usize, height: usize, filter: Filter) -> Result<Frame, String> {
    if width == 0 || height == 0 {
        return Err("height and width must be > 0".into());
    }
    if (width, height) == (f.width, f.height) {
        return Ok(f.clone());
    }
    let down = coefficients(f.height, height, filter);
    let first = down[0].0;
    let last = down.last().map_or(f.height, |(y, k)| y + k.len());
    let mut src = f.clone();
    let mut shift = 0;
    if width != f.width {
        let across = coefficients(f.width, width, filter);
        let mut out = Vec::with_capacity(width * (last - first) * 4);
        for y in first..last {
            let row = f.row(y);
            for (xmin, k) in &across {
                let mut ss = [1i32 << (PRECISION_BITS - 1); 3];
                for (x, c) in k.iter().enumerate() {
                    let p = &row[(xmin + x) * 4..];
                    ss.iter_mut().zip(p).for_each(|(s, v)| *s += *v as i32 * c);
                }
                out.extend_from_slice(&[clip8(ss[0]), clip8(ss[1]), clip8(ss[2]), 255]);
            }
        }
        src = Frame::new(width, last - first, out)?;
        shift = first;
    }
    if height == f.height {
        return Ok(src);
    }
    let mut out = Vec::with_capacity(src.width * height * 4);
    for (ymin, k) in &down {
        for x in 0..src.width {
            let mut ss = [1i32 << (PRECISION_BITS - 1); 3];
            for (y, c) in k.iter().enumerate() {
                let p = &src.row(ymin - shift + y)[x * 4..];
                ss.iter_mut().zip(p).for_each(|(s, v)| *s += *v as i32 * c);
            }
            out.extend_from_slice(&[clip8(ss[0]), clip8(ss[1]), clip8(ss[2]), 255]);
        }
    }
    Frame::new(src.width, height, out)
}

/// A grey picture as a Frame of grey pixels, and back: resized the same way, each channel on its own.
impl TryFrom<Grey> for Frame {
    type Error = String;

    fn try_from(g: Grey) -> Result<Frame, String> {
        Frame::new(g.width, g.height, g.pixels.iter().flat_map(|v| [*v, *v, *v, 255]).collect())
    }
}

impl From<Frame> for Grey {
    fn from(f: Frame) -> Grey {
        Grey { width: f.width, height: f.height, pixels: f.pixels.chunks_exact(4).map(|p| p[0]).collect() }
    }
}
