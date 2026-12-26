//! SkyVox session log.

use crate::canvas::{fill, line, stroke, tint, Rgb};
use crate::island::tokens::reading::{
    ACCENT_DANGER, ACCENT_EMBER_GLOW, ACCENT_LISTEN, ACCENT_SHIMMER, BG_OBSIDIAN,
    BG_OBSIDIAN_CARD, RULE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::mark::Shape;
use crate::transcript::Line;

pub trait Letters {
    fn wrapped(&self, text: &str, px: i32, width: i32, bold: bool) -> Option<Shape>;
    fn mono(&self, text: &str, px: i32) -> Option<Shape>;
}

pub const HEADER: f64 = 46.0;
const EDGE: f64 = 15.0;
const GAP: f64 = 15.0;
const SHELL_RADIUS: f64 = 18.0;
const GRIP: Rgb = TEXT_MUTED;

enum Piece {
    Box { x: i32, y: i32, w: i32, h: i32, radius: i32, color: Rgb, alpha: f64 },
    Words { l: Shape, x: i32, y: i32, color: Rgb },
}

struct Block {
    pieces: Vec<Piece>,
    height: i32,
}

fn role(line: &Line) -> (&'static str, Rgb) {
    match line.who.as_str() {
        "user" => ("[ YOU ]", ACCENT_SHIMMER),
        "assistant" => ("[ SKYVOX ]", ACCENT_LISTEN),
        "tool" => ("[ TOOL ]", ACCENT_EMBER_GLOW),
        "step" => ("[ STEP ]", ACCENT_EMBER_GLOW),
        "guard" => ("[ ! GUARD ]", ACCENT_DANGER),
        _ => match line.tone.as_str() {
            "error" => ("[ ! ERROR ]", ACCENT_DANGER),
            "ok" => ("[ OK ]", ACCENT_LISTEN),
            "wait" => ("[ WAIT ]", ACCENT_EMBER_GLOW),
            "tip" => ("[ TIP ]", ACCENT_SHIMMER),
            _ => ("[ SYS ]", TEXT_SECONDARY),
        },
    }
}

pub struct Chat<'a> {
    letters: &'a dyn Letters,
    scale: f64,
}

impl<'a> Chat<'a> {
    pub fn new(letters: &'a dyn Letters, scale: f64) -> Self {
        Self { letters, scale }
    }

    fn k(&self, v: f64) -> i32 {
        (v * self.scale).round() as i32
    }

    fn block(&self, line: &Line, width: i32, number: usize) -> Option<Block> {
        let (tag, ink) = role(line);
        let main = matches!(line.who.as_str(), "user" | "assistant");
        let card_pad_x = if main { self.k(10.0) } else { 0 };
        let card_pad_y = if main { self.k(9.0) } else { 0 };
        let inner_w = (width - card_pad_x * 2).max(self.k(80.0));
        let indent = self.k(16.0);
        let room = (inner_w - indent - self.k(4.0)).max(self.k(48.0));
        let body = self.letters.wrapped(&line.text, self.k(if main { 15.0 } else { 14.0 }), room, false)?;
        let mut pieces = Vec::with_capacity(14);
        let head = self.k(22.0);
        let at = card_pad_y + head + self.k(7.0);
        let mut bottom = at + body.h;

        // Pre-calculate detail layout so the rounded card backdrop wraps the entire message cleanly.
        let detail_shape = self.letters.wrapped(&line.detail, self.k(13.0), (room - self.k(56.0)).max(self.k(32.0)), false);
        let detail_y = bottom + self.k(6.0);
        if let Some(ref l) = detail_shape {
            bottom = detail_y + l.h;
        }
        let thin = self.k(1.0).max(1);
        let block_h = bottom + thin + card_pad_y;

        if main {
            pieces.push(Piece::Box {
                x: 0,
                y: 0,
                w: width,
                h: block_h,
                radius: self.k(12.0),
                color: BG_OBSIDIAN_CARD,
                alpha: 0.78,
            });
        }

        if let Some(l) = self.letters.mono(tag, self.k(12.5)) {
            let pad = self.k(7.0);
            let bw = l.w + pad * 2;
            pieces.push(Piece::Box {
                x: card_pad_x,
                y: card_pad_y,
                w: bw,
                h: head,
                radius: head / 2,
                color: ink,
                alpha: if main { 0.14 } else { 0.10 },
            });
            pieces.push(Piece::Words { x: card_pad_x + pad, y: card_pad_y + (head - l.h) / 2, l, color: ink });
            if let Some(id) = self.letters.mono(&format!("#{number:03}"), self.k(12.0)) {
                let end = card_pad_x + inner_w - id.w;
                if end > card_pad_x + bw + pad {
                    let pitch = self.k(7.0).max(2);
                    for x in ((card_pad_x + bw + pitch * 2)..(end - pitch)).step_by(pitch as usize) {
                        pieces.push(Piece::Box {
                            x,
                            y: card_pad_y + head / 2,
                            w: self.k(1.5),
                            h: self.k(1.5),
                            radius: 0,
                            color: RULE,
                            alpha: 0.56,
                        });
                    }
                    pieces.push(Piece::Words { x: end, y: card_pad_y + (head - id.h) / 2, l: id, color: TEXT_MUTED });
                }
            }
        }
        pieces.push(Piece::Words {
            l: body,
            x: card_pad_x + indent,
            y: at,
            color: if main { TEXT_PRIMARY } else { TEXT_SECONDARY },
        });
        if let Some(l) = detail_shape {
            if let Some(step) = self.letters.mono("[STEP]", self.k(12.0)) {
                pieces.push(Piece::Words { l: step, x: card_pad_x + indent, y: detail_y + self.k(1.0), color: ACCENT_EMBER_GLOW });
            }
            pieces.push(Piece::Words { l, x: card_pad_x + indent + self.k(56.0), y: detail_y, color: TEXT_SECONDARY });
        }
        // Vertical guide follows the wrapped text height, including multi-line tool details.
        let guide_x = card_pad_x + self.k(6.0);
        let guide_top = card_pad_y + head + self.k(2.0);
        if bottom > guide_top {
            pieces.push(Piece::Box { x: guide_x, y: guide_top, w: thin, h: bottom - guide_top, radius: 0, color: RULE, alpha: 0.68 });
        }
        pieces.push(Piece::Box { x: guide_x, y: bottom, w: self.k(7.0), h: thin, radius: 0, color: ink, alpha: 0.64 });
        Some(Block { pieces, height: block_h })
    }

    fn header(&self, px: &mut [u8], w: i32, h: i32) {
        let header = self.k(HEADER);
        fill(px, w, h, (0, 0, w, header), 0, BG_OBSIDIAN_CARD, 1.0);
        let btn_w = self.k(28.0);
        let btn_h = self.k(24.0);
        let btn_y = (header - btn_h) / 2;
        fill(px, w, h, (self.k(10.0), btn_y, btn_w, btn_h), self.k(10.0), BG_OBSIDIAN, 0.72);
        fill(px, w, h, (w - self.k(10.0) - btn_w, btn_y, btn_w, btn_h), self.k(10.0), BG_OBSIDIAN, 0.72);
        let title = "[ SKYVOX // LOG ]";
        for (label, cx, color) in [
            ("[≡]", self.k(10.0) + btn_w / 2, ACCENT_SHIMMER),
            (title, w / 2, TEXT_SECONDARY),
            ("[×]", w - self.k(10.0) - btn_w / 2, TEXT_SECONDARY),
        ] {
            if let Some(l) = self.letters.mono(label, self.k(13.5)) {
                tint(px, w, h, &l, cx - l.w / 2, (header - l.h) / 2, color);
            }
        }
        fill(px, w, h, (self.k(14.0), header - 1, (w - self.k(28.0)).max(0), 1), 0, RULE, 0.50);
    }

    /// The conversation drawn `w` by `h` pixels, scrolled `back` pixels from its end; how far back that is once kept to
    /// the lines there are.
    pub fn draw(&self, px: &mut [u8], w: i32, h: i32, lines: &[Line], back: i32) -> i32 {
        px.fill(0);
        let shell_r = self.k(SHELL_RADIUS);
        fill(px, w, h, (0, 0, w, h), shell_r, BG_OBSIDIAN, 0.98);
        let (header, edge, gap, foot) = (self.k(HEADER), self.k(EDGE), self.k(GAP), self.k(14.0));
        let mut blocks = Vec::new();
        let mut room = h * 3 + back;                    // enough lines to fill it, scrolled back
        for (index, l) in lines.iter().enumerate().rev() {
            if room <= 0 {
                break;
            }
            if let Some(b) = self.block(l, w - edge * 2, index + 1) {
                room -= b.height + gap;
                blocks.push(b);
            }
        }
        let total: i32 = blocks.iter().map(|b| b.height + gap).sum::<i32>() + foot;
        let back = back.clamp(0, (total - (h - header - foot)).max(0));
        let (body, bh) = (&mut px[(header.min(h) * w * 4) as usize..], (h - header).max(0));    // lines scrolled up
        let mut bottom = bh - foot + back;                                                      // stop at the top bar
        for b in &blocks {
            let top = bottom - b.height;
            if top < bh && bottom > 0 {
                paint(body, w, bh, &b.pieces, edge, top);
            }
            bottom = top - gap;
        }
        self.header(px, w, h);
        for reach in [4.0, 8.0] {                       // subtle corner resize grip inset comfortably inside the 18dp corner
            let (at, low) = (self.scale * 9.0, h as f64 - self.scale * 9.0);
            line(px, w, h, (at, low - reach * self.scale), (at + reach * self.scale, low), 1.1 * self.scale, GRIP);
        }
        clip_rounded_corners(px, w, h, shell_r);
        stroke(px, w, h, (0, 0, w, h), shell_r, 1.0 * self.scale, RULE, 0.42);
        back
    }
}

/// Applies smooth anti-aliased rounded-corner masking so scrolled body and header pixels never bleed past `radius`.
fn clip_rounded_corners(px: &mut [u8], w: i32, h: i32, radius: i32) {
    if w <= 0 || h <= 0 || radius <= 1 {
        return;
    }
    let rad = (radius as f64).min(w as f64 * 0.5).min(h as f64 * 0.5);
    let band = (rad.ceil() as i32 + 1).min(w).min(h);
    let y_ranges = [0..band, (h - band).max(band)..h];
    for yr in y_ranges {
        for py in yr {
            let dy = (rad - py as f64 - 0.5).max(py as f64 + 0.5 - (h as f64 - rad)).max(0.0);
            if dy <= 0.0 {
                continue;
            }
            for xr in [0..band, (w - band).max(band)..w] {
                for px_i in xr {
                    let dx = (rad - px_i as f64 - 0.5).max(px_i as f64 + 0.5 - (w as f64 - rad)).max(0.0);
                    if dx <= 0.0 {
                        continue;
                    }
                    let cov = (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                    if cov < 1.0 {
                        let o = ((py * w + px_i) * 4) as usize;
                        for ch in &mut px[o..o + 4] {
                            *ch = (*ch as f64 * cov).round() as u8;
                        }
                    }
                }
            }
        }
    }
}

fn paint(canvas: &mut [u8], cw: i32, ch: i32, pieces: &[Piece], left: i32, top: i32) {
    for m in pieces {
        match m {
            Piece::Box { x, y, w, h, radius, color, alpha } =>
                fill(canvas, cw, ch, (left + x, top + y, *w, *h), *radius, *color, *alpha),
            Piece::Words { l, x, y, color } => tint(canvas, cw, ch, l, left + x, top + y, *color),
        }
    }
}
