//! The portal's logical rectangles, in stream order. Keep holes between displays:
//! closing them up would move the pointer relative to the image.
use super::portal::Stream;
use kalino_agent_core::frame::{resize_to, Frame, Region};
use std::sync::{Arc, OnceLock};

/// Each sample belongs to one fixed monitor for its lifetime. Keep its scaled
/// copy only until a new sample arrives, even if the other monitors redraw.
pub(super) struct Picture {
    pub raw: Frame,
    scaled: OnceLock<Frame>,
}

impl Picture {
    pub fn new(raw: Frame) -> Self {
        Self { raw, scaled: OnceLock::new() }
    }

    fn logical(&self, w: usize, h: usize) -> &Frame {
        if (self.raw.width, self.raw.height) == (w, h) {
            &self.raw
        } else {
            self.scaled.get_or_init(|| resize_to(&self.raw, w, h))
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Layout {
    pub width: usize,
    pub height: usize,
    regions: Vec<Region>,
}

impl Layout {
    pub fn new(streams: &[Stream]) -> Result<Self, String> {
        let missing = "Multiple monitors require each stream's logical position and size";
        let left = streams.iter().filter_map(|s| s.position.map(|p| p.0)).min().ok_or(missing)?;
        let top = streams.iter().filter_map(|s| s.position.map(|p| p.1)).min().ok_or(missing)?;
        let mut regions: Vec<Region> = Vec::new();
        let (mut width, mut height) = (0, 0);
        for stream in streams {
            let (x, y) = stream.position.ok_or(missing)?;
            let (w, h) = stream.size.filter(|&(w, h)| w > 0 && h > 0).ok_or(missing)?;
            let (x0, y0) = (x.abs_diff(left) as usize, y.abs_diff(top) as usize);
            let limit = "Shared monitors are too large or too far apart";
            let x1 = x0.checked_add(w as usize).ok_or(limit)?;
            let y1 = y0.checked_add(h as usize).ok_or(limit)?;
            width = width.max(x1);
            height = height.max(y1);
            // Bound the allocation even for a sparse layout with extreme signed positions.
            if width > u16::MAX as usize
                || height > u16::MAX as usize
                || width.saturating_mul(height) > 64 * 1024 * 1024
            {
                return Err(limit.into());
            }
            if regions.iter().any(|r| x0 < r.x1 && r.x0 < x1 && y0 < r.y1 && r.y0 < y1) {
                return Err("Shared monitors overlap. Select only one of any mirrored displays.".into());
            }
            regions.push(Region { x0, y0, x1, y1 });
        }
        Ok(Self { width, height, regions })
    }

    /// Logical bounds in the combined image, independent of PipeWire stream order.
    /// The right and bottom edges are exclusive, just like Frame::row.
    pub fn bounds(&self) -> Vec<[usize; 4]> {
        let mut bounds: Vec<_> = self.regions.iter().map(|r| [r.x0, r.y0, r.x1, r.y1]).collect();
        bounds.sort_unstable();
        bounds
    }

    /// From a normalized desktop point to a stream and normalized local point.
    /// Compare in the same space as the action to avoid rounding a seam onto the wrong screen.
    pub fn locate(&self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        let local = |v: f64, start: usize, end: usize, length: usize| {
            let n = length as f64;
            (start as f64 / n..end as f64 / n)
                .contains(&v)
                .then(|| ((v * n - start as f64) / (end - start) as f64).clamp(0., 1f64.next_down()))
        };
        self.regions
            .iter()
            .enumerate()
            .find_map(|(i, r)| Some((i, local(x, r.x0, r.x1, self.width)?, local(y, r.y0, r.y1, self.height)?)))
    }

    /// Clip a drag to each monitor and check that the resulting intervals cover
    /// the whole segment. A gap can be much narrower than the motion steps.
    pub fn covers_drag(&self, (x, y): (f64, f64), (u, v): (f64, f64)) -> bool {
        if self.locate(x, y).is_none() || self.locate(u, v).is_none() {
            return false;
        }
        let clip = |a: f64, b: f64, start: usize, end: usize, size: usize| {
            let lo = start as f64 / size as f64;
            let hi = end as f64 / size as f64;
            if a == b {
                return (lo..hi).contains(&a).then_some((0., 1.));
            }
            let enter = (lo - a) / (b - a);
            let exit = (hi - a) / (b - a);
            Some((enter.min(exit), enter.max(exit)))
        };
        let mut spans = self
            .regions
            .iter()
            .filter_map(|r| {
                let (x0, x1) = clip(x, u, r.x0, r.x1, self.width)?;
                let (y0, y1) = clip(y, v, r.y0, r.y1, self.height)?;
                let (start, end) = (x0.max(y0), x1.min(y1));
                (start < end).then_some((start, end))
            })
            .collect::<Vec<_>>();
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut covered = 0f64;
        for (start, end) in spans {
            if start > covered {
                break;
            }
            covered = covered.max(end);
        }
        covered >= 1.
    }

    pub fn compose(&self, frames: &[Arc<Picture>]) -> Result<Frame, String> {
        if frames.len() != self.regions.len() {
            return Err("Missing monitor frame".into());
        }
        let mut pixels = vec![0; self.width * self.height * 4];
        for (r, frame) in self.regions.iter().zip(frames) {
            let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
            let picture = frame.logical(w, h);
            if (picture.width, picture.height) != (w, h) {
                return Err("Monitor layout changed. Restart screen sharing.".into());
            }
            for y in 0..h {
                let start = ((r.y0 + y) * self.width + r.x0) * 4;
                pixels[start..start + w * 4].copy_from_slice(picture.row(y));
            }
        }
        Frame::new(self.width, self.height, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(x: i32, y: i32, w: i32, h: i32) -> Stream {
        Stream { position: Some((x, y)), size: Some((w, h)), ..Default::default() }
    }

    #[test]
    fn mixed_scale_negative_origin_and_holes() {
        let layout = Layout::new(&[stream(0, -1, 2, 2), stream(-3, 0, 3, 2)]).unwrap();
        assert_eq!((layout.width, layout.height), (5, 3));
        assert_eq!(layout.bounds(), [[0, 1, 3, 3], [3, 0, 5, 2]]);
        let a = Frame::new(4, 4, vec![11; 4 * 4 * 4]).unwrap();
        let b = Frame::new(5, 3, vec![22; 5 * 3 * 4]).unwrap();
        let frames = [a, b].map(|frame| Arc::new(Picture::new(frame)));
        let image = layout.compose(&frames).unwrap();
        for (y, row) in [[0, 0, 0, 11, 11], [22, 22, 22, 11, 11], [22, 22, 22, 0, 0]].iter().enumerate() {
            for (x, &pixel) in row.iter().enumerate() {
                assert_eq!(&image.row(y)[x * 4..][..4], &[pixel; 4]);
                let hit = layout.locate(x as f64 / 5., y as f64 / 3.);
                assert_eq!(
                    hit.map(|p| p.0),
                    match pixel {
                        11 => Some(0),
                        22 => Some(1),
                        _ => None,
                    }
                );
            }
        }
        assert_eq!(layout.locate(0.6, 0.), Some((0, 0., 0.)));
        assert_eq!(layout.locate(0.3, 2. / 3.), Some((1, 0.5, 0.5)));
        assert!(layout.locate(1., 0.).is_none());
        assert!(layout.locate(f64::NAN, 0.).is_none());
        assert!(layout.compose(&frames[..1]).is_err());
    }

    #[test]
    fn drag_must_cross_the_shared_edge_in_both_directions() {
        // The right screen is shorter and higher. Only its bottom half
        // touches the left screen. Stream order is intentionally reversed.
        let layout = Layout::new(&[stream(0, -2, 5, 4), stream(-5, 0, 5, 8)]).unwrap();
        for (a, b, valid) in [
            ((0.1, 0.3), (0.9, 0.3), true),
            ((0.1, 0.2), (0.9, 0.2), true),
            ((0.1, 0.5), (0.9, 0.1), true),
            ((0.1, 0.8), (0.9, 0.2), false),
            ((0.5, 0.4), (0.4, 0.3), false),
            ((0.5, 0.1), (0.5, 0.3), true),
            ((0.5, 0.1), (0.5, 0.7), false),
        ] {
            assert_eq!(layout.covers_drag(a, b), valid);
            assert_eq!(layout.covers_drag(b, a), valid);
        }
    }

    #[test]
    fn a_redraw_on_one_display_keeps_the_other_scaled_picture() {
        let layout = Layout::new(&[stream(0, 0, 1, 1), stream(1, 0, 1, 1)]).unwrap();
        let sample = |w, pixel| Arc::new(Picture::new(Frame::new(w, 1, vec![pixel; 4 * w]).unwrap()));
        let mut frames = [sample(2, 11), sample(1, 22)];
        assert_eq!(layout.compose(&frames).unwrap().pixels, [11, 11, 11, 11, 22, 22, 22, 22]);
        let cached = frames[0].scaled.get().unwrap().pixels.as_ptr();
        assert!(frames[1].scaled.get().is_none());
        frames[1] = sample(1, 33);
        assert_eq!(layout.compose(&frames).unwrap().pixels, [11, 11, 11, 11, 33, 33, 33, 33]);
        assert_eq!(frames[0].scaled.get().unwrap().pixels.as_ptr(), cached);
        frames[0] = sample(2, 44);
        assert_eq!(layout.compose(&frames).unwrap().pixels, [44, 44, 44, 44, 33, 33, 33, 33]);
    }

    #[test]
    fn ambiguous_or_unbounded_layouts_are_rejected() {
        let first = stream(i32::MIN, 0, 640, 480);
        for other in [
            Stream::default(),
            first.clone(),
            stream(i32::MAX, 1, 1, 1),
            stream(0, 0, 0, 1),
            stream(i32::MIN + 639, 479, 10, 10),
        ] {
            assert!(Layout::new(&[first.clone(), other]).is_err());
        }
    }
}
