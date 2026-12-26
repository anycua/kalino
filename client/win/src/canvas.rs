//! Pixels painted on the agent's own windows (the overlay, the conversation panel): shapes and lettering laid in a colour
//! onto premultiplied BGRA rows, the way the platform puts them on the screen.

use crate::mark::Shape;

pub type Rgb = (u8, u8, u8);

/// A colour laid over the pixel at `o`, covering `a` of it (0 to 1).
fn over(canvas: &mut [u8], o: usize, color: Rgb, a: f64) {
    let under = &mut canvas[o..o + 4];
    for (k, v) in [color.2, color.1, color.0].iter().enumerate() {
        under[k] = (*v as f64 * a + under[k] as f64 * (1.0 - a)).round() as u8;
    }
    under[3] = (255.0 * a + under[3] as f64 * (1.0 - a)).round() as u8;
}

/// Lettering on a dark rounded box, laid onto the overlay's premultiplied pixels with its top left at (x, y).
pub fn lay(canvas: &mut [u8], cw: i32, ch: i32, l: &Shape, x: i32, y: i32, radius: i32) {
    let r = radius as f64;
    for j in 0..l.h {
        let py = y + j;
        if py < 0 || py >= ch {
            continue;
        }
        for i in 0..l.w {
            let px = x + i;
            if px < 0 || px >= cw {
                continue;
            }
            // outside the rounded corners: nothing
            let (dx, dy) = ((r - i as f64 - 0.5).max(i as f64 + 0.5 - (l.w as f64 - r)).max(0.0),
                            (r - j as f64 - 0.5).max(j as f64 + 0.5 - (l.h as f64 - r)).max(0.0));
            let edge = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if edge <= 0.0 {
                continue;
            }
            let c = l.cover[(j * l.w + i) as usize] as f64 / 255.0;
            let back = crate::island::tokens::BG_ALPHA_ONLINE * edge;
            let a = c * edge + back * (1.0 - c);
            let v = (255.0 * c * edge).round() as u8;
            let o = ((py * cw + px) * 4) as usize;
            canvas[o..o + 4].copy_from_slice(&[v, v, v, (a * 255.0).round() as u8]);
        }
    }
}

/// Lettering's coverage laid onto the canvas in a colour, its top left at (x, y), over what is there.
pub fn tint(canvas: &mut [u8], cw: i32, ch: i32, l: &Shape, x: i32, y: i32, color: Rgb) {
    tint_alpha(canvas, cw, ch, l, x, y, color, 1.0);
}

/// Lettering's coverage laid onto the canvas in a colour scaled by `alpha` (0..=1), over what is there.
pub fn tint_alpha(canvas: &mut [u8], cw: i32, ch: i32, l: &Shape, x: i32, y: i32, color: Rgb, alpha: f64) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    for j in 0..l.h {
        let py = y + j;
        if py < 0 || py >= ch {
            continue;
        }
        for i in 0..l.w {
            let px = x + i;
            if px < 0 || px >= cw {
                continue;
            }
            let c = (l.cover[(j * l.w + i) as usize] as f64 / 255.0) * alpha;
            if c <= 0.0 {
                continue;
            }
            over(canvas, ((py * cw + px) * 4) as usize, color, c);
        }
    }
}

/// A rounded box of `radius` in a colour at `alpha`, over what is there.
pub fn fill(canvas: &mut [u8], cw: i32, ch: i32, r: (i32, i32, i32, i32), radius: i32, color: Rgb, alpha: f64) {
    let (x0, y0, w, h) = r;
    let rad = (radius as f64).max(0.5);                 // square corners: whole pixels to the edge
    for j in 0..h {
        let py = y0 + j;
        if py < 0 || py >= ch {
            continue;
        }
        for i in 0..w {
            let px = x0 + i;
            if px < 0 || px >= cw {
                continue;
            }
            let (dx, dy) = ((rad - i as f64 - 0.5).max(i as f64 + 0.5 - (w as f64 - rad)).max(0.0),
                            (rad - j as f64 - 0.5).max(j as f64 + 0.5 - (h as f64 - rad)).max(0.0));
            let a = alpha * (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            over(canvas, ((py * cw + px) * 4) as usize, color, a);
        }
    }
}

/// A triangle through three points in a colour, over what is there (edges smoothed by sampling each pixel 4 by 4).
pub fn triangle(canvas: &mut [u8], cw: i32, ch: i32, p: [(f64, f64); 3], color: Rgb) {
    let side = |a: (f64, f64), b: (f64, f64), x: f64, y: f64| (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0);
    let turn = side(p[0], p[1], p[2].0, p[2].1).signum();
    let (x0, x1) = (p.iter().map(|q| q.0).fold(f64::MAX, f64::min), p.iter().map(|q| q.0).fold(f64::MIN, f64::max));
    let (y0, y1) = (p.iter().map(|q| q.1).fold(f64::MAX, f64::min), p.iter().map(|q| q.1).fold(f64::MIN, f64::max));
    for py in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(ch) {
        for px in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(cw) {
            let mut inside = 0;
            for s in 0..16 {
                let (x, y) = (px as f64 + (s % 4) as f64 / 4.0 + 0.125, py as f64 + (s / 4) as f64 / 4.0 + 0.125);
                if (0..3).all(|i| side(p[i], p[(i + 1) % 3], x, y) * turn >= 0.0) {
                    inside += 1;
                }
            }
            if inside == 0 {
                continue;
            }
            let a = inside as f64 / 16.0;
            over(canvas, ((py * cw + px) * 4) as usize, color, a);
        }
    }
}

/// A line of `width` pixels with round ends in a colour, over what is there.
pub fn line(canvas: &mut [u8], cw: i32, ch: i32, a: (f64, f64), b: (f64, f64), width: f64, color: Rgb) {
    let r = width / 2.0;
    let long = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).max(1e-9);
    for py in ((a.1.min(b.1) - r).floor() as i32).max(0)..((a.1.max(b.1) + r).ceil() as i32 + 1).min(ch) {
        for px in ((a.0.min(b.0) - r).floor() as i32).max(0)..((a.0.max(b.0) + r).ceil() as i32 + 1).min(cw) {
            let (x, y) = (px as f64 + 0.5 - a.0, py as f64 + 0.5 - a.1);
            let along = ((x * (b.0 - a.0) + y * (b.1 - a.1)) / long).clamp(0.0, 1.0);       // the nearest point of it
            let off = ((x - along * (b.0 - a.0)).powi(2) + (y - along * (b.1 - a.1)).powi(2)).sqrt();
            let c = (r + 0.5 - off).clamp(0.0, 1.0);
            if c > 0.0 {
                over(canvas, ((py * cw + px) * 4) as usize, color, c);
            }
        }
    }
}

/// An anti-aliased inner border stroke of a rounded box, drawn with an exact signed distance field.
pub fn stroke(
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    r: (i32, i32, i32, i32),
    radius: i32,
    width: f64,
    color: Rgb,
    alpha: f64,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 || width <= 0.0 {
        return;
    }
    let (x0, y0, w, h) = r;
    if w <= 0 || h <= 0 {
        return;
    }
    let half_w = w as f64 * 0.5;
    let half_h = h as f64 * 0.5;
    let rad = (radius as f64).min(half_w).min(half_h).max(0.5);
    let bx = (half_w - rad).max(0.0);
    let by = (half_h - rad).max(0.0);
    let half_stroke = width * 0.5;

    for j in 0..h {
        let py = y0 + j;
        if py < 0 || py >= ch {
            continue;
        }
        let dy = (j as f64 + 0.5 - half_h).abs() - by;
        for i in 0..w {
            let px = x0 + i;
            if px < 0 || px >= cw {
                continue;
            }
            let dx = (i as f64 + 0.5 - half_w).abs() - bx;
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
            let inside = dx.max(dy).min(0.0);
            let dist = outside + inside - rad;
            let cov = (half_stroke + 0.5 - (dist + half_stroke).abs()).clamp(0.0, 1.0);
            let a = cov * alpha;
            if a <= 0.0 {
                continue;
            }
            over(canvas, ((py * cw + px) * 4) as usize, color, a);
        }
    }
}

/// An anti-aliased filled circle at sub-pixel centre `(cx, cy)`.
pub fn circle(canvas: &mut [u8], cw: i32, ch: i32, cx: f64, cy: f64, radius: f64, color: Rgb, alpha: f64) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 || radius <= 0.0 {
        return;
    }
    let x0 = ((cx - radius - 1.0).floor() as i32).max(0);
    let x1 = ((cx + radius + 1.0).ceil() as i32).min(cw);
    let y0 = ((cy - radius - 1.0).floor() as i32).max(0);
    let y1 = ((cy + radius + 1.0).ceil() as i32).min(ch);
    for py in y0..y1 {
        let dy = py as f64 + 0.5 - cy;
        for px in x0..x1 {
            let dx = px as f64 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
            let a = cov * alpha;
            if a <= 0.0 {
                continue;
            }
            over(canvas, ((py * cw + px) * 4) as usize, color, a);
        }
    }
}
