use crate::{
    engine::{Engine, Snapshot},
    slideshow::Transition,
};
use std::time::{Duration, Instant};

const FADE: Duration = Duration::from_millis(150);
const SLIDE: Duration = Duration::from_millis(280);
const LOAD_LIMIT: Duration = Duration::from_secs(3);
const OVERLAY: &str = "1";

pub struct PhotoTransition {
    pub target: i64,
    style: Transition,
    outgoing: Snapshot,
    slide_in: Option<Snapshot>,
    pixels: Vec<u8>,
    requested: Instant,
    started: Option<Instant>,
    last_drawn: Option<(u8, (i32, i32))>,
}

impl PhotoTransition {
    pub fn begin(
        mpv: &Engine,
        target: i64,
        display: (i32, i32),
        style: Transition,
        previous: Option<Self>,
    ) -> Option<Self> {
        let now = Instant::now();
        let outgoing = match previous {
            Some(mut animation) if animation.started.is_none() => {
                // A quick second press before the new frame arrived: keep
                // the same visible image while the newer target loads.
                animation.target = target;
                animation.requested = now;
                animation.style = style;
                return Some(animation);
            }
            Some(animation) if animation.last_drawn.is_some_and(|(alpha, _)| alpha == 255) => {
                animation.outgoing
            }
            Some(mut animation) if animation.slide_in.is_some() => {
                // The last slide bitmap already contains both frames.
                animation.outgoing.pixels = animation.pixels;
                animation.outgoing
            }
            Some(animation) => {
                let mut shot = mpv.snapshot()?;
                // Preserve the visible blend if another navigation interrupts it.
                if same_size(&shot, &animation.outgoing)
                    && let Some((alpha, _)) = animation.last_drawn
                {
                    for (dst, src) in shot.pixels.iter_mut().zip(animation.outgoing.pixels) {
                        *dst = ((u16::from(*dst) * u16::from(255 - alpha)
                            + u16::from(src) * u16::from(alpha)
                            + 127)
                            / 255) as u8;
                    }
                }
                shot
            }
            None => mpv.snapshot()?,
        };
        show(mpv, &outgoing, &outgoing.pixels, display).then_some(Self {
            target,
            style,
            outgoing,
            slide_in: None,
            pixels: Vec::new(),
            requested: now,
            started: None,
            last_drawn: Some((255, display)),
        })
    }

    pub fn ready(&mut self, mpv: &Engine, id: i64) {
        if self.target == id && self.started.is_none() {
            if self.style == Transition::Slide {
                self.slide_in = mpv
                    .snapshot()
                    .filter(|shot| same_size(shot, &self.outgoing));
            }
            self.started = Some(Instant::now());
        }
    }

    pub fn started(&self) -> bool {
        self.started.is_some()
    }

    pub fn clear(mpv: &Engine) {
        let _ = mpv.command(&["overlay-remove", OVERLAY]);
    }

    pub fn draw(&mut self, mpv: &Engine, display: (i32, i32), now: Instant) -> bool {
        let alpha = if let Some(start) = self.started {
            let duration = if self.slide_in.is_some() { SLIDE } else { FADE };
            opacity(now.duration_since(start), duration)
        } else if now.duration_since(self.requested) >= LOAD_LIMIT {
            return false;
        } else {
            255
        };
        if alpha == 0 {
            return false;
        }
        if self.last_drawn == Some((alpha, display)) {
            return true;
        }
        let pixels = if alpha == 255 {
            &self.outgoing.pixels
        } else {
            self.pixels.resize(self.outgoing.pixels.len(), 0);
            if let Some(incoming) = &self.slide_in {
                let columns = (self.outgoing.width * usize::from(255 - alpha) + 127) / 255;
                slide(&self.outgoing, incoming, columns, &mut self.pixels);
            } else {
                // Premultiplied BGRA reveals the incoming frame beneath the overlay.
                for (dst, &src) in self.pixels.iter_mut().zip(&self.outgoing.pixels) {
                    *dst = ((u16::from(src) * u16::from(alpha) + 127) / 255) as u8;
                }
            }
            &self.pixels
        };
        self.last_drawn = Some((alpha, display));
        show(mpv, &self.outgoing, pixels, display)
    }
}

fn same_size(a: &Snapshot, b: &Snapshot) -> bool {
    (a.width, a.height) == (b.width, b.height)
}

fn show(mpv: &Engine, shot: &Snapshot, pixels: &[u8], display: (i32, i32)) -> bool {
    mpv.bitmap_overlay(
        OVERLAY,
        (shot.width, shot.height),
        pixels,
        (0, 0, display.0, display.1),
    )
}

fn slide(outgoing: &Snapshot, incoming: &Snapshot, columns: usize, pixels: &mut [u8]) {
    let stride = outgoing.width * 4;
    let shift = columns * 4;
    for ((dst, out), next) in pixels
        .chunks_exact_mut(stride)
        .zip(outgoing.pixels.chunks_exact(stride))
        .zip(incoming.pixels.chunks_exact(stride))
    {
        let (left, right) = dst.split_at_mut(stride - shift);
        left.copy_from_slice(&out[shift..]);
        right.copy_from_slice(&next[..shift]);
    }
}

fn opacity(elapsed: Duration, duration: Duration) -> u8 {
    let portion = elapsed.as_secs_f64() / duration.as_secs_f64();
    (255.0 * (1.0 - portion).max(0.0)).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blends_directly_over_150_ms() {
        assert_eq!(opacity(Duration::ZERO, FADE), 255);
        assert_eq!(opacity(Duration::from_millis(75), FADE), 128);
        assert_eq!(opacity(FADE, FADE), 0);
    }

    #[test]
    fn slide_pushes_both_photos_across_each_row() {
        let shot = |values: [u8; 6]| Snapshot {
            width: 3,
            height: 2,
            pixels: values.into_iter().flat_map(|value| [value; 4]).collect(),
        };
        let outgoing = shot([1, 2, 3, 4, 5, 6]);
        let incoming = shot([7, 8, 9, 10, 11, 12]);
        let mut pixels = vec![0; 24];
        slide(&outgoing, &incoming, 1, &mut pixels);
        assert_eq!(pixels, shot([2, 3, 7, 5, 6, 10]).pixels);
    }
}
