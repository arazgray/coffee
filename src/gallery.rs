//! Background thumbnails for the filmstrip. Only the player renders the main photo.
use crate::{
    crop::Bounds,
    engine::{Engine, Event, Snapshot},
};
use image::{RgbImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const THUMB_LIMIT: usize = 96 * 1024 * 1024;
const STRIP: &str = "6";
pub const DEFAULT_HEIGHT: i32 = 122;

#[derive(Clone, Copy)]
pub struct View<'a> {
    pub files: &'a [PathBuf],
    pub height: i32,
    pub first: usize,
    pub selected: usize,
    pub rendered: usize,
    pub failed: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Strip {
    pub bounds: Bounds,
    pub tiles: Vec<(usize, Bounds)>,
}

#[derive(Default)]
struct ResultSet {
    thumbnails: HashMap<usize, Arc<[u8]>>,
    rendered: usize,
}

struct Shared {
    files: Arc<[PathBuf]>,
    results: Mutex<ResultSet>,
    focus: AtomicUsize,
    cancelled: AtomicBool,
    failed: AtomicBool,
}

pub struct Gallery {
    shared: Arc<Shared>,
    pub height: i32,
    first: usize,
    selected: usize,
    visible: usize,
    drag: Option<(i32, i32)>,
    started: bool,
    drawn: Option<(Strip, Vec<usize>)>,
    decoded: HashMap<usize, RgbImage>,
}

impl Gallery {
    pub fn new(files: &[PathBuf]) -> Self {
        let shared = Arc::new(Shared {
            files: files.into(),
            results: Mutex::default(),
            focus: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });
        Self {
            shared,
            height: DEFAULT_HEIGHT,
            first: 0,
            selected: 0,
            visible: 1,
            drag: None,
            started: false,
            drawn: None,
            decoded: HashMap::new(),
        }
    }

    pub fn start_rendering(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let worker = Arc::clone(&self.shared);
        if thread::Builder::new()
            .name("coffee-gallery".into())
            .spawn(move || render_folder(worker))
            .is_err()
        {
            self.shared.failed.store(true, Relaxed);
        }
    }

    pub fn view(&self) -> View<'_> {
        View {
            files: &self.shared.files,
            height: self.height,
            first: self.first,
            selected: self.selected,
            rendered: self.shared.results.lock().unwrap().rendered,
            failed: self.shared.failed.load(Relaxed),
        }
    }

    pub fn file(&self, index: usize) -> Option<&Path> {
        self.shared.files.get(index).map(PathBuf::as_path)
    }

    pub fn select(&mut self, index: usize) {
        self.selected = index;
        if index < self.first {
            self.first = index;
        } else if index >= self.first + self.visible {
            self.first = index + 1 - self.visible;
        }
        self.shared.focus.store(index, Relaxed);
    }

    pub fn scroll(&mut self, by: i32) {
        self.first = self
            .first
            .saturating_add_signed(by as isize)
            .min(self.shared.files.len().saturating_sub(self.visible));
        self.shared
            .focus
            .store(self.first + self.visible / 2, Relaxed);
    }

    pub fn begin_resize(&mut self, logical_y: i32, height: i32) {
        self.drag = Some((logical_y, height));
    }

    pub fn resize_to(&mut self, logical_y: i32) {
        if let Some((start, original)) = self.drag {
            self.height = (original + start - logical_y).clamp(66, 260);
        }
    }

    pub fn end_resize(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub fn draw(&mut self, mpv: &Engine, strip: Option<&Strip>) {
        let Some(strip) = strip else {
            if self.drawn.take().is_some() {
                let _ = mpv.command(&["overlay-remove", STRIP]);
            }
            self.decoded.clear();
            return;
        };
        self.visible = strip.tiles.len().max(1);
        let ready = {
            let results = self.shared.results.lock().unwrap();
            strip
                .tiles
                .iter()
                .filter_map(|&(index, bounds)| {
                    Some((index, bounds, results.thumbnails.get(&index)?.clone()))
                })
                .collect::<Vec<_>>()
        };
        let indices = ready.iter().map(|(index, _, _)| *index).collect::<Vec<_>>();
        if self
            .drawn
            .as_ref()
            .is_some_and(|(previous, cached)| previous == strip && *cached == indices)
        {
            return;
        }
        let (x, y, width, height) = strip.bounds;
        let size = (width as usize, height as usize);
        if size.0.saturating_mul(size.1) > 4 * 1024 * 1024 {
            return;
        }
        let mut atlas = vec![0; size.0 * size.1 * 4];
        self.decoded.retain(|index, _| indices.contains(index));
        for (index, bounds, bytes) in ready {
            // Decode only new thumbnails when another worker result arrives
            // or the row is resized. The retained set is limited to the viewport.
            if let std::collections::hash_map::Entry::Vacant(entry) = self.decoded.entry(index)
                && let Some(image) = jpeg(&bytes)
            {
                entry.insert(image);
            }
            if let Some(image) = self.decoded.get(&index) {
                let tile = fit((image.width(), image.height()), bounds);
                let image = image::imageops::resize(
                    image,
                    tile.2 as u32,
                    tile.3 as u32,
                    FilterType::Triangle,
                );
                for (row, pixels) in image.as_raw().chunks_exact(tile.2 as usize * 3).enumerate() {
                    let start = ((tile.1 - y) as usize + row) * size.0 + (tile.0 - x) as usize;
                    for (out, rgb) in atlas[start * 4..][..tile.2 as usize * 4]
                        .chunks_exact_mut(4)
                        .zip(pixels.chunks_exact(3))
                    {
                        out.copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
                    }
                }
            }
        }
        if mpv.bitmap_overlay(STRIP, size, &atlas, strip.bounds) {
            self.drawn = Some((strip.clone(), indices));
        }
    }
}

impl Drop for Gallery {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Relaxed);
    }
}

fn fit((w, h): (u32, u32), (x, y, width, height): Bounds) -> Bounds {
    let scale = (f64::from(width) / f64::from(w)).min(f64::from(height) / f64::from(h));
    let (w, h) = (
        ((f64::from(w) * scale).round() as i32).clamp(1, width),
        ((f64::from(h) * scale).round() as i32).clamp(1, height),
    );
    (x + (width - w) / 2, y + (height - h) / 2, w, h)
}

fn jpeg(bytes: &[u8]) -> Option<RgbImage> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .ok()
        .map(|image| image.into_rgb8())
}

fn encode(image: &RgbImage, quality: u8) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(image)
        .ok()?;
    Some(bytes)
}

fn render_folder(shared: Arc<Shared>) {
    let Ok(mpv) = Engine::gallery_decoder() else {
        shared.failed.store(true, Relaxed);
        return;
    };
    let mut pending = (0..shared.files.len()).collect::<BTreeSet<_>>();
    let mut thumbnails = THUMB_LIMIT;
    while !pending.is_empty() && !shared.cancelled.load(Relaxed) {
        let focus = shared.focus.load(Relaxed);
        let before = pending.range(..focus).next_back().copied();
        let after = pending.range(focus..).next().copied();
        let index = before
            .into_iter()
            .chain(after)
            .min_by_key(|i| i.abs_diff(focus))
            .unwrap();
        pending.remove(&index);
        let mut thumbnail = None;
        if ready(&mpv, &shared.files[index], &shared.cancelled)
            && let Some(photo) = mpv.gallery_thumbnail().and_then(rgb)
            && let Some(bytes) = encode(&photo, 76)
            && let Some(left) = thumbnails.checked_sub(bytes.len())
        {
            thumbnails = left;
            thumbnail = Some(Arc::from(bytes));
        }
        let mut results = shared.results.lock().unwrap();
        if let Some(thumb) = thumbnail {
            results.thumbnails.insert(index, thumb);
        }
        results.rendered += 1;
    }
}

fn rgb(snapshot: Snapshot) -> Option<RgbImage> {
    let pixels = snapshot
        .pixels
        .chunks_exact(4)
        .flat_map(|rgba| [rgba[0], rgba[1], rgba[2]])
        .collect();
    RgbImage::from_raw(snapshot.width as u32, snapshot.height as u32, pixels)
}

fn ready(mpv: &Engine, path: &Path, cancelled: &AtomicBool) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    // A late restart from the previous item must not be mistaken for the
    // next image. Observe its start and first presented frame in order.
    if mpv.command(&["loadfile", path, "replace"]).is_err() {
        return false;
    }
    let mut started = false;
    let deadline = Instant::now() + Duration::from_secs(35);
    while !cancelled.load(Relaxed) && Instant::now() < deadline {
        match mpv.event(0.05) {
            Some(Event::Start(_)) => started = true,
            Some(Event::FrameReady) if started && mpv.get("path").as_str() == Some(path) => {
                return true;
            }
            Some(Event::End { error: Some(_), .. }) if started => return false,
            Some(Event::Shutdown) => return false,
            _ => {}
        }
    }
    let _ = mpv.command(&["stop"]);
    false
}
