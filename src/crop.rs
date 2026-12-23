use resvg::tiny_skia::{Paint, Pixmap, Rect, Transform};

pub type Point = (i32, i32);
pub type Bounds = (i32, i32, i32, i32);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Edges {
    low: Point,
    high: Point,
}

#[derive(Clone, Copy)]
enum Side {
    Low,
    High,
}

#[derive(Clone, Copy)]
enum Drag {
    Draw(Point),
    Move(Point, Edges),
    Resize(Point, Edges, [Option<Side>; 2]),
}

#[derive(Default)]
pub struct Selection {
    edges: Option<Edges>,
    drag: Option<Drag>,
}

pub fn source_point((x, y): Point, (left, top, w, h): Bounds, (iw, ih): (u32, u32)) -> Point {
    let map = |pos: i32, origin: i32, span: i32, pixels: u32| {
        let value = (f64::from(pos) - f64::from(origin)) * f64::from(pixels) / f64::from(span);
        value.round().clamp(0.0, f64::from(pixels)) as i32
    };
    (map(x, left, w, iw), map(y, top, h, ih))
}

pub fn contains((x, y): Point, (left, top, w, h): Bounds) -> bool {
    (left..left + w).contains(&x) && (top..top + h).contains(&y)
}

impl Selection {
    pub fn rect(&self) -> Option<Bounds> {
        let Edges { low, high } = self.edges?;
        let (w, h) = (high.0 - low.0, high.1 - low.1);
        (w > 0 && h > 0).then_some((low.0, low.1, w, h))
    }

    pub fn clear(&mut self) -> bool {
        self.drag = None;
        self.edges.take().is_some()
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn finish(&mut self) {
        self.drag = None;
        if self.rect().is_none() {
            self.edges = None;
        }
    }

    pub fn snap(&mut self, size: (u32, u32), unit: (u32, u32)) {
        let Some(Edges { low, high }) = self.edges else {
            return;
        };
        let align = |lo: i32, hi: i32, span: u32, unit: u32| {
            let unit = unit as i32;
            (
                lo + (-lo).rem_euclid(unit),
                hi - (hi - span as i32).rem_euclid(unit),
            )
        };
        let (l, r) = align(low.0, high.0, size.0, unit.0);
        let (t, b) = align(low.1, high.1, size.1, unit.1);
        self.edges = (l < r && t < b).then_some(Edges {
            low: (l, t),
            high: (r, b),
        });
    }

    pub fn begin(&mut self, point: Point, view: Bounds, size: (u32, u32)) -> bool {
        if !contains(point, view) {
            return false;
        }
        let start = source_point(point, view, size);
        if let Some((x, y, w, h)) = self.rect() {
            let (left, top, vw, vh) = view;
            let hit = |pos, origin, span, pixels, a, b| {
                let project =
                    |n| f64::from(origin) + f64::from(n) * f64::from(span) / f64::from(pixels);
                let (a, b, p) = (project(a), project(b), f64::from(pos));
                // Leave room to grab the center, even when the box is small.
                let slop = ((b - a) / 3.0).clamp(0.5, 8.0);
                let side = if (p - a).abs() <= slop && (p - a).abs() <= (p - b).abs() {
                    Some(Side::Low)
                } else if (p - b).abs() <= slop {
                    Some(Side::High)
                } else {
                    None
                };
                (p >= a - slop && p <= b + slop, side)
            };
            let (in_x, x_side) = hit(point.0, left, vw, size.0, x, x + w);
            let (in_y, y_side) = hit(point.1, top, vh, size.1, y, y + h);
            if in_x && in_y {
                let edges = self.edges.unwrap();
                self.drag = Some(if x_side.is_some() || y_side.is_some() {
                    Drag::Resize(start, edges, [x_side, y_side])
                } else {
                    Drag::Move(start, edges)
                });
                return true;
            }
        }
        self.edges = Some(Edges {
            low: start,
            high: start,
        });
        self.drag = Some(Drag::Draw(start));
        true
    }

    pub fn update(&mut self, point: Point, view: Bounds, size: (u32, u32)) -> bool {
        let Some(drag) = self.drag else { return false };
        let p = source_point(point, view, size);
        let edges = match drag {
            Drag::Draw(start) => Edges {
                low: (start.0.min(p.0), start.1.min(p.1)),
                high: (start.0.max(p.0), start.1.max(p.1)),
            },
            Drag::Move(start, edges) => {
                let dx = (p.0 - start.0).clamp(-edges.low.0, size.0 as i32 - edges.high.0);
                let dy = (p.1 - start.1).clamp(-edges.low.1, size.1 as i32 - edges.high.1);
                Edges {
                    low: (edges.low.0 + dx, edges.low.1 + dy),
                    high: (edges.high.0 + dx, edges.high.1 + dy),
                }
            }
            Drag::Resize(start, edges, sides) => {
                let adjust = |side, delta: i32, low: i32, high: i32, limit: i32| match side {
                    Some(Side::Low) => ((low + delta).clamp(0, high - 1), high),
                    Some(Side::High) => (low, (high + delta).clamp(low + 1, limit)),
                    None => (low, high),
                };
                let (l, r) = adjust(
                    sides[0],
                    p.0 - start.0,
                    edges.low.0,
                    edges.high.0,
                    size.0 as i32,
                );
                let (t, b) = adjust(
                    sides[1],
                    p.1 - start.1,
                    edges.low.1,
                    edges.high.1,
                    size.1 as i32,
                );
                Edges {
                    low: (l, t),
                    high: (r, b),
                }
            }
        };
        let changed = self.edges != Some(edges);
        self.edges = Some(edges);
        changed
    }

    pub fn draw(&self, preview: &mut Pixmap, (sx, sy): (f32, f32), (dx, dy): (f32, f32)) {
        let Some((x, y, w, h)) = self.rect() else {
            return;
        };
        let (pw, ph) = (preview.width() as f32, preview.height() as f32);
        let (l, t, r, b) = (
            x as f32 * sx + dx,
            y as f32 * sy + dy,
            (x + w) as f32 * sx + dx,
            (y + h) as f32 * sy + dy,
        );
        let mut paint = Paint::default();
        let mut fill = |(x1, y1, x2, y2), gray, alpha| {
            if let Some(rect) = Rect::from_ltrb(x1, y1, x2, y2) {
                paint.set_color_rgba8(gray, gray, gray, alpha);
                preview.fill_rect(rect, &paint, Transform::identity(), None);
            }
        };
        for area in [
            (0.0, 0.0, pw, t),
            (0.0, b, pw, ph),
            (0.0, t, l, b),
            (r, t, pw, b),
        ] {
            fill(area, 0, 160);
        }
        if r - l > 45.0 && b - t > 45.0 {
            for fraction in [1.0 / 3.0, 2.0 / 3.0] {
                let x = l + (r - l) * fraction;
                let y = t + (b - t) * fraction;
                fill((x, t, x + 1.0, b), 255, 110);
                fill((l, y, r, y + 1.0), 255, 110);
            }
        }
        for line in [
            (l - 1.0, t - 1.0, r + 1.0, t + 1.0),
            (l - 1.0, b - 1.0, r + 1.0, b + 1.0),
            (l - 1.0, t, l + 1.0, b),
            (r - 1.0, t, r + 1.0, b),
        ] {
            fill(line, 255, 255);
        }
        let mx = (l + r) / 2.0;
        let my = (t + b) / 2.0;
        let corners = [(l, t), (r, t), (l, b), (r, b)];
        let mids = [(mx, t), (mx, b), (l, my), (r, my)];
        for (x, y) in corners
            .into_iter()
            .chain(mids.into_iter().filter(|_| r - l > 24.0 && b - t > 24.0))
        {
            if !(0.0..=pw).contains(&x) || !(0.0..=ph).contains(&y) {
                continue;
            }
            let cx = x.clamp(4.0_f32.min(pw / 2.0), (pw - 4.0).max(pw / 2.0));
            let cy = y.clamp(4.0_f32.min(ph / 2.0), (ph - 4.0).max(ph / 2.0));
            fill((cx - 4.0, cy - 4.0, cx + 4.0, cy + 4.0), 25, 255);
            fill((cx - 3.0, cy - 3.0, cx + 3.0, cy + 3.0), 255, 255);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_and_resizes_without_leaving_the_image() {
        let mut crop = Selection::default();
        let size = (200, 100);
        let view = (20, 10, 400, 200);
        assert!(crop.begin((80, 50), view, size));
        crop.update((240, 130), view, size);
        crop.finish();
        assert_eq!(crop.rect(), Some((30, 20, 80, 40)));

        assert!(crop.begin((160, 90), view, size));
        crop.update((600, 120), view, size);
        crop.finish();
        assert_eq!(crop.rect(), Some((120, 35, 80, 40)));

        assert!(crop.begin((260, 80), view, size));
        crop.update((220, 64), view, size);
        crop.finish();
        assert_eq!(crop.rect(), Some((100, 27, 100, 48)));

        // Drag only the bottom edge; keep the other three edges in place.
        assert!(crop.begin((300, 160), view, size));
        crop.update((355, 260), view, size);
        crop.finish();
        assert_eq!(crop.rect(), Some((100, 27, 100, 73)));
    }
}
