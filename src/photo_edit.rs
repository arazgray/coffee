use crate::{
    crop::{self, Bounds, Point, Selection},
    engine::{Engine, Snapshot},
    photos::PanBounds,
};
use resvg::tiny_skia::{
    Color, FilterQuality, IntRect, IntSize, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint,
    Stroke, Transform,
};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::{BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const OVERLAY: &str = "4";
const UNDO_STEPS: usize = 50;
const UNDO_BYTES: usize = 256 * 1024 * 1024;
const TILE_SIZE: u32 = 64;

pub const WIDTHS: [u8; 4] = [4, 12, 32, 64];
pub const COLORS: [(&str, &str, [u8; 3]); 6] = [
    ("White", "FFFFFF", [255, 255, 255]),
    ("Black", "111111", [17, 17, 17]),
    ("Red", "F04452", [240, 68, 82]),
    ("Yellow", "FFD447", [255, 212, 71]),
    ("Green", "42D978", [66, 217, 120]),
    ("Blue", "4C94FF", [76, 148, 255]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Crop,
    Pencil,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Undo,
    Tool(Tool),
    ApplyCrop,
    Width(u8),
    Color(usize),
    RotateLeft,
    RotateRight,
    FlipHorizontal,
    FlipVertical,
    Copy,
    Save,
    Close,
    KeepEditing,
}

pub struct Editor {
    pixels: Arc<Pixmap>,
    pub tool: Option<Tool>,
    pub width: u8,
    pub color: usize,
    pub confirm_close: bool,
    pub saving: bool,
    crop: Selection,
    video_grid: Option<(u32, u32)>,
    stroke: Option<BrushStroke>,
    undo: VecDeque<UndoStep>,
    undo_bytes: usize,
    revision: u64,
    saved_revision: u64,
    latest_revision: u64,
    view_steps: i32,
    view_pan: [f64; 2],
    pan_drag: Option<(Point, [f64; 2])>,
    preview: Option<EditViewport>,
    preview_pixels: Option<Pixmap>,
    crop_background: Option<(EditViewport, Pixmap)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EditViewport {
    pub base: Bounds,
    pub canvas: Bounds,
    pub image: Bounds,
    pub visible: Bounds,
}

impl EditViewport {
    pub fn map(self, map: impl Fn(Bounds) -> Bounds) -> Self {
        Self {
            base: map(self.base),
            canvas: map(self.canvas),
            image: map(self.image),
            visible: map(self.visible),
        }
    }

    fn pan_bounds(self) -> PanBounds {
        let ((x, y, w, h), (ix, iy, iw, ih)) = (self.canvas, self.image);
        PanBounds::from_margins(
            (w, h),
            [ix - x, x + w - ix - iw, iy - y, y + h - iy - ih].map(i64::from),
        )
    }
}

struct BrushStroke {
    last: Point,
    revision: u64,
    tiles: Tiles,
}

type Tiles = HashMap<(u32, u32), Pixmap>;

enum Before {
    Crop(Arc<Pixmap>),
    Stroke(Tiles),
    Transform(Edit),
}

impl Before {
    fn bytes(&self) -> usize {
        match self {
            Self::Crop(pixels) => pixels.data().len(),
            Self::Stroke(tiles) => tiles.values().map(|p| p.data().len()).sum(),
            Self::Transform(_) => 0,
        }
    }
}

struct UndoStep {
    revision: u64,
    before: Before,
}

impl Editor {
    pub fn new(snapshot: Snapshot) -> Result<Self, String> {
        Ok(Self {
            pixels: Arc::new(raster(snapshot)?),
            tool: None,
            width: WIDTHS[1],
            color: 2,
            confirm_close: false,
            saving: false,
            crop: Selection::default(),
            video_grid: None,
            stroke: None,
            undo: VecDeque::new(),
            undo_bytes: 0,
            revision: 0,
            saved_revision: 0,
            latest_revision: 0,
            view_steps: 0,
            view_pan: [0.0; 2],
            pan_drag: None,
            preview: None,
            preview_pixels: None,
            crop_background: None,
        })
    }

    pub fn pixels(&self) -> Arc<Pixmap> {
        Arc::clone(&self.pixels)
    }

    pub fn video(snapshot: Snapshot, grid: (u32, u32)) -> Result<Self, String> {
        let mut editor = Self::new(snapshot)?;
        editor.video_grid = Some(grid);
        editor.tool = Some(Tool::Crop);
        Ok(editor)
    }

    pub fn video_crop(&self) -> bool {
        self.video_grid.is_some()
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pixels.width(), self.pixels.height())
    }

    pub fn changed(&self) -> bool {
        self.revision != self.saved_revision
    }

    pub fn mark_saved(&mut self) {
        self.saved_revision = self.revision;
    }

    pub fn can_undo(&self) -> bool {
        self.stroke.is_some() || !self.undo.is_empty()
    }

    pub fn dragging(&self) -> bool {
        self.stroke.is_some() || self.crop.dragging() || self.pan_drag.is_some()
    }

    pub fn panning(&self) -> bool {
        self.pan_drag.is_some()
    }

    pub fn can_pan(&self, point: Point, view: EditViewport) -> bool {
        !self.video_crop()
            && !self.confirm_close
            && !self.saving
            && self.tool.is_none()
            && crop::contains(point, view.visible)
            && view.pan_bounds().can_pan()
    }

    pub fn viewport(&self, base: Bounds, canvas: Bounds) -> EditViewport {
        let scale = (f64::from(self.view_steps) / 5.0).exp2();
        let (x, y, w, h) = base;
        let (cx, cy, cw, ch) = canvas;
        let axis = |origin: i32, span: i32, available: i32, pan: f64| {
            let size = (f64::from(span) * scale).round().max(1.0) as i32;
            let limit = f64::from((size - available).max(0)) / 2.0;
            let offset = (pan * f64::from(size)).clamp(-limit, limit).round() as i32;
            (origin + (span - size) / 2 + offset, size)
        };
        let (ix, iw) = axis(x, w, cw, self.view_pan[0]);
        let (iy, ih) = axis(y, h, ch, self.view_pan[1]);
        let (vx, vy) = (ix.max(cx), iy.max(cy));
        let visible = (
            vx,
            vy,
            (ix + iw).min(cx + cw) - vx,
            (iy + ih).min(cy + ch) - vy,
        );
        EditViewport {
            base,
            canvas,
            image: (ix, iy, iw, ih),
            visible,
        }
    }

    pub fn zoom_at(&mut self, point: Point, view: EditViewport, direction: i32) {
        if self.video_crop()
            || self.saving
            || self.confirm_close
            || self.dragging()
            || !crop::contains(point, view.canvas)
        {
            return;
        }
        let steps = (self.view_steps + direction).clamp(0, 20);
        if steps != self.view_steps {
            let current = self.viewport(view.base, view.canvas);
            let factor = (f64::from(steps - self.view_steps) / 5.0).exp2();
            let cursor = [
                f64::from(point.0 - view.canvas.0),
                f64::from(point.1 - view.canvas.1),
            ];
            self.view_pan = current.pan_bounds().zoom_at(self.view_pan, cursor, factor);
            self.view_steps = steps;
        }
    }

    pub fn finish_drag(&mut self) {
        self.pan_drag = None;
        if self.crop.dragging()
            && let Some(grid) = self.video_grid
        {
            let size = self.size();
            self.crop.snap(size, grid);
            self.preview = None;
        }
        self.crop.finish();
        if let Some(stroke) = self.stroke.take() {
            self.remember(stroke.revision, Before::Stroke(stroke.tiles));
        }
    }

    pub fn cancel_crop(&mut self) -> bool {
        let cleared = self.crop.clear();
        if cleared {
            self.preview = None;
        }
        cleared
    }

    pub fn crop_size(&self) -> Option<(i32, i32)> {
        self.crop_bounds().map(|(_, _, w, h)| (w, h))
    }

    pub fn crop_bounds(&self) -> Option<Bounds> {
        self.crop.rect()
    }

    pub fn begin(&mut self, point: Point, view: EditViewport) -> bool {
        if self.confirm_close || self.saving || !crop::contains(point, view.visible) {
            return false;
        }
        if self.tool.is_none() {
            if self.can_pan(point, view) {
                self.pan_drag = Some((point, self.view_pan));
                return true;
            }
            return false;
        }
        self.finish_drag();
        let bounds = view.image;
        let size = self.size();
        match self.tool {
            Some(Tool::Crop) => {
                self.crop.begin(point, bounds, size);
                self.preview = None;
            }
            Some(Tool::Pencil) => {
                let point = crop::source_point(point, bounds, size);
                self.stroke = Some(BrushStroke {
                    last: point,
                    revision: self.advance_revision(),
                    tiles: Tiles::new(),
                });
                self.mark(point, point);
            }
            None => unreachable!(),
        }
        true
    }

    pub fn drag(&mut self, point: Point, view: EditViewport) {
        if let Some((origin, pan)) = self.pan_drag {
            self.view_pan = view.pan_bounds().drag(
                pan,
                [f64::from(point.0 - origin.0), f64::from(point.1 - origin.1)],
            );
            return;
        }
        let bounds = view.image;
        let size = self.size();
        if self.crop.update(point, bounds, size) {
            self.preview = None;
        }
        if let Some(stroke) = &mut self.stroke {
            let point = crop::source_point(point, bounds, size);
            if point != stroke.last {
                let previous = std::mem::replace(&mut stroke.last, point);
                self.mark(previous, point);
            }
        }
    }

    fn mark(&mut self, from: Point, to: Point) {
        // Keep each original tile once per stroke, including the fringes of
        // the antialiasing, instead of retaining a full bitmap per pencil drag.
        let (iw, ih) = self.size();
        let pad = i32::from(self.width.div_ceil(2)) + 2;
        let first_x = (from.0.min(to.0) - pad).max(0) as u32 / TILE_SIZE;
        let first_y = (from.1.min(to.1) - pad).max(0) as u32 / TILE_SIZE;
        let last_x = ((from.0.max(to.0) + pad) as u32).min(iw - 1) / TILE_SIZE;
        let last_y = ((from.1.max(to.1) + pad) as u32).min(ih - 1) / TILE_SIZE;
        if let Some(stroke) = &mut self.stroke {
            for ty in first_y..=last_y {
                for tx in first_x..=last_x {
                    let (x, y) = (tx * TILE_SIZE, ty * TILE_SIZE);
                    stroke.tiles.entry((x, y)).or_insert_with(|| {
                        let tile = IntRect::from_xywh(
                            x as i32,
                            y as i32,
                            TILE_SIZE.min(iw - x),
                            TILE_SIZE.min(ih - y),
                        )
                        .unwrap();
                        self.pixels
                            .clone_rect(tile)
                            .expect("tile is within the photo")
                    });
                }
            }
        }
        let width = f32::from(self.width);
        let [r, g, b] = COLORS[self.color].2;
        let paint = Paint {
            shader: resvg::tiny_skia::Shader::SolidColor(Color::from_rgba8(r, g, b, 255)),
            ..Paint::default()
        };
        let image = Arc::make_mut(&mut self.pixels);
        if from == to {
            if let Some(dot) = PathBuilder::from_circle(from.0 as f32, from.1 as f32, width / 2.0) {
                image.fill_path(
                    &dot,
                    &paint,
                    resvg::tiny_skia::FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        } else {
            let mut line = PathBuilder::new();
            line.move_to(from.0 as f32, from.1 as f32);
            line.line_to(to.0 as f32, to.1 as f32);
            if let Some(line) = line.finish() {
                image.stroke_path(
                    &line,
                    &paint,
                    &Stroke {
                        width,
                        line_cap: LineCap::Round,
                        ..Stroke::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }
        self.preview = None;
        self.crop_background = None;
    }

    pub fn apply(&mut self, action: Edit) -> Result<(), String> {
        self.finish_drag();
        match action {
            Edit::Undo => self.undo()?,
            Edit::Tool(tool) => {
                self.cancel_crop();
                self.tool = (self.tool != Some(tool)).then_some(tool);
                self.crop_background = None;
            }
            Edit::Width(width) => self.width = width,
            Edit::Color(index) => self.color = index,
            Edit::ApplyCrop => {
                if let Some((x, y, w, h)) = self.crop.rect() {
                    let image = IntRect::from_xywh(x, y, w as u32, h as u32)
                        .and_then(|rect| self.pixels.clone_rect(rect))
                        .ok_or("Couldn’t crop this photo.")?;
                    let old = std::mem::replace(&mut self.pixels, Arc::new(image));
                    self.commit(Before::Crop(old));
                    self.tool = None;
                }
            }
            Edit::RotateLeft | Edit::RotateRight | Edit::FlipHorizontal | Edit::FlipVertical => {
                transform(&mut self.pixels, action)?;
                self.commit(Before::Transform(match action {
                    Edit::RotateLeft => Edit::RotateRight,
                    Edit::RotateRight => Edit::RotateLeft,
                    _ => action,
                }));
            }
            _ => {}
        }
        Ok(())
    }

    fn advance_revision(&mut self) -> u64 {
        self.latest_revision += 1;
        std::mem::replace(&mut self.revision, self.latest_revision)
    }

    fn commit(&mut self, before: Before) {
        let revision = self.advance_revision();
        self.remember(revision, before);
        self.crop.clear();
        self.preview = None;
        self.crop_background = None;
    }

    fn remember(&mut self, revision: u64, before: Before) {
        self.undo_bytes += before.bytes();
        self.undo.push_back(UndoStep { revision, before });
        while self.undo.len() > 1 && (self.undo.len() > UNDO_STEPS || self.undo_bytes > UNDO_BYTES)
        {
            self.undo_bytes -= self.undo.pop_front().unwrap().before.bytes();
        }
    }

    fn undo(&mut self) -> Result<(), String> {
        let Some(step) = self.undo.back() else {
            return Ok(());
        };
        if let Before::Transform(action) = step.before {
            transform(&mut self.pixels, action)?;
        }
        let step = self.undo.pop_back().unwrap();
        self.undo_bytes -= step.before.bytes();
        match step.before {
            Before::Crop(previous) => self.pixels = previous,
            Before::Transform(_) => {}
            Before::Stroke(tiles) => {
                let image = Arc::make_mut(&mut self.pixels);
                let width = image.width() as usize;
                let pixels = image.pixels_mut();
                for ((x, y), tile) in tiles {
                    let tile_w = tile.width() as usize;
                    for (row, source) in tile.pixels().chunks_exact(tile_w).enumerate() {
                        let dest = (y as usize + row) * width + x as usize;
                        pixels[dest..dest + tile_w].copy_from_slice(source);
                    }
                }
            }
        }
        self.revision = step.revision;
        self.crop.clear();
        self.preview = None;
        self.crop_background = None;
        Ok(())
    }

    pub fn render(&mut self, mpv: &Engine, view: Option<EditViewport>) {
        let Some(view) = view else {
            Self::clear_overlay(mpv);
            self.preview = None;
            return;
        };
        if self.preview == Some(view) {
            return;
        }
        let (x, y, w, h) = view.visible;
        if w <= 0 || h <= 0 {
            Self::clear_overlay(mpv);
            self.preview = None;
            return;
        }
        let ratio = (1536.0 / w.max(h) as f32).min(1.0);
        let (pw, ph) = (
            (w as f32 * ratio).round().max(1.0) as u32,
            (h as f32 * ratio).round().max(1.0) as u32,
        );
        let (iw, ih) = self.size();
        let (x_ratio, y_ratio) = (pw as f32 / w as f32, ph as f32 / h as f32);
        let (ix, iy, image_w, image_h) = view.image;
        let scale = (
            image_w as f32 * x_ratio / iw as f32,
            image_h as f32 * y_ratio / ih as f32,
        );
        let offset = ((ix - x) as f32 * x_ratio, (iy - y) as f32 * y_ratio);
        let fits = |pixmap: &Pixmap| pixmap.width() == pw && pixmap.height() == ph;
        if !self.preview_pixels.as_ref().is_some_and(fits) {
            self.preview_pixels = Pixmap::new(pw, ph);
        }
        let Some(preview) = &mut self.preview_pixels else {
            return;
        };
        if let Some((_, background)) = self
            .crop_background
            .as_ref()
            .filter(|(cached, pixmap)| *cached == view && fits(pixmap))
        {
            // Moving a crop box changes its shading, not the underlying image.
            preview.data_mut().copy_from_slice(background.data());
        } else {
            preview.fill(Color::TRANSPARENT);
            preview.draw_pixmap(
                0,
                0,
                self.pixels.as_ref().as_ref(),
                &PixmapPaint {
                    quality: FilterQuality::Bilinear,
                    ..PixmapPaint::default()
                },
                Transform::from_scale(scale.0, scale.1).post_translate(offset.0, offset.1),
                None,
            );
            if self.tool == Some(Tool::Crop) {
                self.crop_background = Some((view, preview.clone()));
            }
        }
        self.crop.draw(preview, scale, offset);
        for pixel in preview.data_mut().as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        if mpv.bitmap_overlay(
            OVERLAY,
            (pw as usize, ph as usize),
            preview.data(),
            view.visible,
        ) {
            self.preview = Some(view);
        }
    }

    pub fn clear_overlay(mpv: &Engine) {
        let _ = mpv.command(&["overlay-remove", OVERLAY]);
    }
}

fn transform(image: &mut Arc<Pixmap>, action: Edit) -> Result<(), String> {
    let (w, h) = (image.width() as usize, image.height() as usize);
    match action {
        Edit::FlipHorizontal => {
            for row in Arc::make_mut(image).pixels_mut().chunks_exact_mut(w) {
                row.reverse();
            }
        }
        Edit::FlipVertical => {
            let (top, bottom) = Arc::make_mut(image)
                .pixels_mut()
                .split_at_mut(h.div_ceil(2) * w);
            for (a, b) in top.chunks_exact_mut(w).zip(bottom.rchunks_exact_mut(w)) {
                a.swap_with_slice(b);
            }
        }
        Edit::RotateLeft | Edit::RotateRight => {
            let mut output =
                Pixmap::new(h as u32, w as u32).ok_or("Couldn’t transform this photo.")?;
            let (src, dst) = (image.pixels(), output.pixels_mut());
            let right = action == Edit::RotateRight;
            // A tiled transpose keeps the strided writes in cache.
            const TILE: usize = 32;
            for x0 in (0..w).step_by(TILE) {
                let x1 = (x0 + TILE).min(w);
                for y0 in (0..h).step_by(TILE) {
                    let y1 = (y0 + TILE).min(h);
                    for y in y0..y1 {
                        for (x, &pixel) in (x0..x1).zip(&src[y * w + x0..y * w + x1]) {
                            let (row, col) = if right {
                                (x, h - 1 - y)
                            } else {
                                (w - 1 - x, y)
                            };
                            dst[row * h + col] = pixel;
                        }
                    }
                }
            }
            *image = Arc::new(output);
        }
        _ => unreachable!(),
    }
    Ok(())
}

pub fn raster(snapshot: Snapshot) -> Result<Pixmap, String> {
    IntSize::from_wh(snapshot.width as u32, snapshot.height as u32)
        .and_then(|size| Pixmap::from_vec(snapshot.pixels, size))
        .ok_or_else(|| "Couldn’t read this photo’s pixels.".into())
}

pub struct SavedCopy {
    pub path: PathBuf,
    pub png_fallback: bool,
}

pub fn save_copy(source: &Path, photo: &Pixmap) -> Result<SavedCopy, String> {
    use image::ImageFormat as Format;
    let parent = source
        .parent()
        .filter(|_| source.is_absolute())
        .ok_or("Save copy needs a local photo.")?;
    let stem = source.file_stem().ok_or("The photo has no filename.")?;
    let ext = source
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let format = match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => Some(Format::Jpeg),
        "png" | "apng" => Some(Format::Png),
        "webp" => Some(Format::WebP),
        "gif" => Some(Format::Gif),
        "bmp" => Some(Format::Bmp),
        "tif" | "tiff" | "tff" => Some(Format::Tiff),
        "ico" if photo.width() <= 256 && photo.height() <= 256 => Some(Format::Ico),
        "qoi" => Some(Format::Qoi),
        "tga" => Some(Format::Tga),
        _ => None,
    };
    let png_fallback = format.is_none();
    let extension = if png_fallback { "png" } else { ext };
    let error = |e: &dyn std::fmt::Display| format!("Couldn’t save photo: {e}");
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| error(&e))?;
    {
        let mut out = BufWriter::new(file.as_file());
        let (w, h) = (photo.width(), photo.height());
        match format.unwrap_or(Format::Png) {
            Format::Png => {
                let mut encoder = png::Encoder::new(&mut out, w, h);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
                encoder.set_compression(png::Compression::Fast);
                if extension.eq_ignore_ascii_case("apng") {
                    encoder.set_animated(1, 0).map_err(|e| error(&e))?;
                }
                let mut writer = encoder.write_header().map_err(|e| error(&e))?;
                writer
                    .write_image_data(photo.data())
                    .map_err(|e| error(&e))?;
                writer.finish().map_err(|e| error(&e))?;
            }
            Format::Jpeg => {
                let pixels = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, photo.data())
                    .ok_or("Couldn’t read this photo’s pixels.")?;
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95)
                    .encode_image(&pixels)
                    .map_err(|e| error(&e))?;
            }
            format => {
                image::write_buffer_with_format(
                    &mut out,
                    photo.data(),
                    w,
                    h,
                    image::ExtendedColorType::Rgba8,
                    format,
                )
                .map_err(|e| error(&e))?;
            }
        }
        out.flush().map_err(|e| error(&e))?;
    }
    // Encode once. Claim the first free name atomically, even if another
    // window is saving a copy of the same original at the same time.
    for number in 1..=10_000 {
        let mut name = stem.to_os_string();
        name.push("-edited");
        if number > 1 {
            name.push(format!("-{number}"));
        }
        name.push(".");
        name.push(extension);
        let path = parent.join(name);
        match file.persist_noclobber(&path) {
            Ok(_) => return Ok(SavedCopy { path, png_fallback }),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => file = e.file,
            Err(e) => return Err(error(&e)),
        }
    }
    Err("Couldn’t find a free name for the edited copy.".into())
}

pub fn copy(clipboard: &mut Option<arboard::Clipboard>, photo: &Pixmap) -> Result<(), String> {
    let error = |e| format!("Couldn’t copy photo: {e}");
    if clipboard.is_none() {
        *clipboard = Some(arboard::Clipboard::new().map_err(error)?);
    }
    clipboard
        .as_mut()
        .unwrap()
        .set_image(arboard::ImageData {
            width: photo.width() as usize,
            height: photo.height() as usize,
            bytes: Cow::Borrowed(photo.data()),
        })
        .map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(w: usize, h: usize) -> Editor {
        let pixels = (0..w * h).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        Editor::new(Snapshot {
            width: w,
            height: h,
            pixels,
        })
        .unwrap()
    }

    fn red(editor: &Editor) -> Vec<u8> {
        editor.pixels.pixels().iter().map(|p| p.red()).collect()
    }

    #[test]
    fn rotations_handle_partial_tiles_and_flips_keep_shared_pixels_unchanged() {
        let (w, h) = (65, 33);
        let mut editor = editor(w, h);
        let original = editor.pixels();
        for action in [
            Edit::RotateLeft,
            Edit::RotateRight,
            Edit::FlipHorizontal,
            Edit::FlipVertical,
        ] {
            editor.apply(action).unwrap();
            let after = red(&editor);
            let (out_w, out_h) = editor.size();
            for y in 0..out_h as usize {
                for x in 0..out_w as usize {
                    let (sx, sy) = match action {
                        Edit::RotateLeft => (w - 1 - y, x),
                        Edit::RotateRight => (y, h - 1 - x),
                        Edit::FlipHorizontal => (w - 1 - x, y),
                        Edit::FlipVertical => (x, h - 1 - y),
                        _ => unreachable!(),
                    };
                    assert_eq!(after[y * out_w as usize + x], (sy * w + sx) as u8);
                }
            }
            editor.apply(Edit::Undo).unwrap();
            assert_eq!(editor.pixels().data(), original.data());
        }
    }

    #[test]
    fn rotates_and_flips_a_nonsquare_photo() {
        let mut photo = editor(3, 2);
        photo.apply(Edit::RotateRight).unwrap();
        assert_eq!(photo.size(), (2, 3));
        assert_eq!(red(&photo), [3, 0, 4, 1, 5, 2]);
        photo.apply(Edit::RotateLeft).unwrap();
        assert_eq!(photo.size(), (3, 2));
        assert_eq!(red(&photo), [0, 1, 2, 3, 4, 5]);
        photo.apply(Edit::FlipHorizontal).unwrap();
        assert_eq!(red(&photo), [2, 1, 0, 5, 4, 3]);
        photo.apply(Edit::FlipVertical).unwrap();
        assert_eq!(red(&photo), [5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn crop_uses_source_coordinates_and_accepts_reverse_drags() {
        let mut photo = editor(6, 4);
        let bounds = photo.viewport((100, 40, 300, 200), (100, 40, 300, 200));
        photo.apply(Edit::Tool(Tool::Crop)).unwrap();
        assert!(!photo.begin((99, 50), bounds));
        assert!(photo.begin((350, 190), bounds));
        assert!(photo.crop_size().is_none());
        photo.drag((150, 20), bounds);
        assert_eq!(photo.crop_size(), Some((4, 3)));
        photo.apply(Edit::ApplyCrop).unwrap();
        assert_eq!(photo.size(), (4, 3));
        assert_eq!(red(&photo), [1, 2, 3, 4, 7, 8, 9, 10, 13, 14, 15, 16]);
    }

    #[test]
    fn pencil_width_and_color_survive_png_export_without_overwriting() {
        let mut photo = editor(64, 32);
        let bounds = photo.viewport((0, 0, 128, 64), (0, 0, 128, 64));
        photo.apply(Edit::Tool(Tool::Pencil)).unwrap();
        photo.apply(Edit::Width(12)).unwrap();
        photo.apply(Edit::Color(5)).unwrap();
        assert!(photo.begin((32, 32), bounds));
        photo.drag((96, 32), bounds);
        photo.finish_drag();
        photo.apply(Edit::FlipVertical).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("copy.png");
        std::fs::write(&source, b"original").unwrap();
        let output = save_copy(&source, &photo.pixels).unwrap();
        assert_eq!(output.path, temp.path().join("copy-edited.png"));
        let data = std::fs::read(&output.path).unwrap();
        let second = save_copy(&source, &editor(1, 1).pixels).unwrap();
        assert_eq!(second.path, temp.path().join("copy-edited-2.png"));
        assert_eq!(std::fs::read(&output.path).unwrap(), data);
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        let pixels = Pixmap::decode_png(&data).unwrap();
        assert_eq!(pixels.pixel(32, 19).unwrap().blue(), 255);
        assert_eq!(pixels.pixel(32, 25).unwrap().blue(), 0);
        assert_eq!(pixels.pixel(32, 19).unwrap().red(), 76);
    }

    #[test]
    fn a_jpeg_copy_is_a_jpeg_and_unsupported_formats_fall_back_to_png() {
        let temp = tempfile::tempdir().unwrap();
        let photo = editor(8, 6);
        let jpeg = save_copy(&temp.path().join("Portrait.JPEG"), &photo.pixels).unwrap();
        assert_eq!(jpeg.path, temp.path().join("Portrait-edited.JPEG"));
        assert_eq!(image::open(jpeg.path).unwrap().width(), 8);
        assert!(!jpeg.png_fallback);
        let svg = save_copy(&temp.path().join("Artwork.svg"), &photo.pixels).unwrap();
        assert_eq!(svg.path, temp.path().join("Artwork-edited.png"));
        assert!(svg.png_fallback);
    }

    #[test]
    fn zoomed_crop_coordinates_are_mapped_to_the_original_pixels() {
        let mut photo = editor(200, 200);
        let frame = (0, 0, 200, 200);
        let start = photo.viewport(frame, frame);
        for _ in 0..5 {
            photo.zoom_at((100, 100), start, 1);
        }
        let zoomed = photo.viewport(frame, frame);
        assert_eq!(zoomed.image, (-100, -100, 400, 400));
        assert_eq!(zoomed.visible, frame);
        assert!(photo.begin((100, 100), zoomed));
        photo.drag((150, 100), zoomed);
        photo.finish_drag();
        let panned = photo.viewport(frame, frame);
        assert_eq!(panned.image, (-50, -100, 400, 400));
        photo.apply(Edit::Tool(Tool::Crop)).unwrap();
        assert!(photo.begin((20, 20), panned));
        photo.drag((120, 120), panned);
        assert_eq!(photo.crop_bounds(), Some((35, 60, 50, 50)));
    }

    #[test]
    fn undo_restores_a_complete_stroke_crop_and_transform() {
        let mut photo = editor(150, 115);
        let original = photo.pixels();
        photo.apply(Edit::Tool(Tool::Pencil)).unwrap();
        let view = photo.viewport((0, 0, 150, 115), (0, 0, 150, 115));
        photo.apply(Edit::Width(32)).unwrap();
        assert!(photo.begin((14, 13), view));
        photo.drag((91, 72), view);
        photo.drag((139, 96), view);
        photo.finish_drag();
        let painted = photo.pixels();
        assert_ne!(painted.data(), original.data());
        assert!(photo.changed());
        photo.mark_saved();
        assert!(!photo.changed());

        photo.apply(Edit::Tool(Tool::Crop)).unwrap();
        photo.begin((20, 25), view);
        photo.drag((135, 97), view);
        photo.apply(Edit::ApplyCrop).unwrap();
        photo.apply(Edit::RotateRight).unwrap();
        assert_eq!(photo.size(), (72, 115));
        photo.apply(Edit::Undo).unwrap();
        assert_eq!(photo.size(), (115, 72));
        photo.apply(Edit::Undo).unwrap();
        assert_eq!(photo.pixels().data(), painted.data());
        assert!(!photo.changed());
        photo.apply(Edit::Undo).unwrap();
        assert_eq!(photo.pixels().data(), original.data());
        assert!(photo.changed()); // undo moved past the last saved revision
        assert!(!photo.can_undo());
    }
}
