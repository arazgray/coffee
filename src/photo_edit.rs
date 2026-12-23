use crate::{
    crop::{self, Bounds, Point, Selection},
    engine::{Engine, Snapshot},
};
use resvg::tiny_skia::{
    Color, FilterQuality, IntRect, IntSize, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint,
    Stroke, Transform,
};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::BufWriter,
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
    preview: Option<Bounds>,
    preview_pixels: Option<Pixmap>,
    crop_background: Option<Pixmap>,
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
        self.stroke.is_some() || self.crop.dragging()
    }

    pub fn finish_drag(&mut self) {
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

    pub fn begin(&mut self, point: Point, bounds: Bounds) -> bool {
        if self.tool.is_none()
            || self.confirm_close
            || self.saving
            || !crop::contains(point, bounds)
        {
            return false;
        }
        self.finish_drag();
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

    pub fn drag(&mut self, point: Point, bounds: Bounds) {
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

    pub fn render(&mut self, mpv: &Engine, bounds: Option<Bounds>) {
        let Some(bounds @ (_, _, w, h)) = bounds else {
            Self::clear_overlay(mpv);
            self.preview = None;
            return;
        };
        if self.preview == Some(bounds) {
            return;
        }
        let ratio = (1536.0 / w.max(h) as f32).min(1.0);
        let (pw, ph) = (
            (w as f32 * ratio).round().max(1.0) as u32,
            (h as f32 * ratio).round().max(1.0) as u32,
        );
        let (iw, ih) = self.size();
        let fits = |pixmap: &Pixmap| pixmap.width() == pw && pixmap.height() == ph;
        if !self.preview_pixels.as_ref().is_some_and(fits) {
            self.preview_pixels = Pixmap::new(pw, ph);
        }
        let Some(preview) = &mut self.preview_pixels else {
            return;
        };
        if let Some(background) = self.crop_background.as_ref().filter(|pixmap| fits(pixmap)) {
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
                Transform::from_scale(pw as f32 / iw as f32, ph as f32 / ih as f32),
                None,
            );
            if self.tool == Some(Tool::Crop) {
                self.crop_background = Some(preview.clone());
            }
        }
        self.crop.draw(preview, (iw, ih));
        for pixel in preview.data_mut().as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        if mpv.bitmap_overlay(OVERLAY, (pw as usize, ph as usize), preview.data(), bounds) {
            self.preview = Some(bounds);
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

pub fn suggested_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem}-edited.png")
}

pub fn save_copy(path: &Path, photo: &Pixmap) -> Result<PathBuf, String> {
    let mut output = path.to_path_buf();
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        let mut name = path.as_os_str().to_os_string();
        name.push(".png");
        output = name.into();
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let error = |e: &dyn std::fmt::Display| format!("Couldn’t save photo: {e}");
    let file = tempfile::NamedTempFile::new_in(parent).map_err(|e| error(&e))?;
    {
        let mut encoder = png::Encoder::new(
            BufWriter::new(file.as_file()),
            photo.width(),
            photo.height(),
        );
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| error(&e))?;
        writer
            .write_image_data(photo.data())
            .map_err(|e| error(&e))?;
        writer.finish().map_err(|e| error(&e))?;
    }
    // Treat the original and all other existing files alike: never overwrite.
    file.persist_noclobber(&output).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            "That file already exists. Choose a different name.".into()
        } else {
            error(&e)
        }
    })?;
    Ok(output)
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
        let bounds = (100, 40, 300, 200);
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
        let bounds = (0, 0, 128, 64);
        photo.apply(Edit::Tool(Tool::Pencil)).unwrap();
        photo.apply(Edit::Width(12)).unwrap();
        photo.apply(Edit::Color(5)).unwrap();
        assert!(photo.begin((32, 32), bounds));
        photo.drag((96, 32), bounds);
        photo.finish_drag();
        photo.apply(Edit::FlipVertical).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let output = save_copy(&temp.path().join("copy"), &photo.pixels).unwrap();
        assert_eq!(output.extension().unwrap(), "png");
        let data = std::fs::read(&output).unwrap();
        assert!(save_copy(&output, &editor(1, 1).pixels).is_err());
        assert_eq!(std::fs::read(&output).unwrap(), data);
        let pixels = Pixmap::decode_png(&data).unwrap();
        assert_eq!(pixels.pixel(32, 19).unwrap().blue(), 255);
        assert_eq!(pixels.pixel(32, 25).unwrap().blue(), 0);
        assert_eq!(pixels.pixel(32, 19).unwrap().red(), 76);
    }

    #[test]
    fn undo_restores_a_complete_stroke_crop_and_transform() {
        let mut photo = editor(150, 115);
        let original = photo.pixels();
        photo.apply(Edit::Tool(Tool::Pencil)).unwrap();
        let view = (0, 0, 150, 115);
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
