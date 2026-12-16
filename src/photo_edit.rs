use crate::engine::{Engine, Snapshot};
use resvg::tiny_skia::{
    Color, FilterQuality, IntRect, IntSize, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint, Rect,
    Stroke, Transform,
};
use std::{
    borrow::Cow,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::Arc,
};

const OVERLAY: &str = "4";
pub type Point = (i32, i32);
pub type Bounds = (i32, i32, i32, i32);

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
    pub changed: bool,
    pub confirm_close: bool,
    pub saving: bool,
    crop: Option<(Point, Point)>,
    cursor: Option<Point>,
    preview: Option<Bounds>,
}

impl Editor {
    pub fn new(snapshot: Snapshot) -> Result<Self, String> {
        Ok(Self {
            pixels: Arc::new(raster(snapshot)?),
            tool: None,
            width: WIDTHS[1],
            color: 2,
            changed: false,
            confirm_close: false,
            saving: false,
            crop: None,
            cursor: None,
            preview: None,
        })
    }

    pub fn pixels(&self) -> Arc<Pixmap> {
        Arc::clone(&self.pixels)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pixels.width(), self.pixels.height())
    }

    pub fn dragging(&self) -> bool {
        self.cursor.is_some()
    }

    pub fn cancel_drag(&mut self) {
        self.cursor = None;
    }

    pub fn cancel_crop(&mut self) -> bool {
        if self.crop.take().is_some() {
            self.preview = None;
            self.cancel_drag();
            true
        } else {
            false
        }
    }

    pub fn crop_size(&self) -> Option<(i32, i32)> {
        self.crop_rect().map(|(_, _, w, h)| (w, h))
    }

    fn crop_rect(&self) -> Option<Bounds> {
        let ((ax, ay), (bx, by)) = self.crop?;
        (ax != bx && ay != by).then(|| {
            (
                ax.min(bx),
                ay.min(by),
                ax.abs_diff(bx) as i32,
                ay.abs_diff(by) as i32,
            )
        })
    }

    fn source_point(&self, (x, y): Point, (left, top, w, h): Bounds) -> Point {
        let (iw, ih) = self.size();
        let map = |pos: i32, start: i32, view: i32, source: u32| {
            let value = f64::from(pos - start) * f64::from(source) / f64::from(view);
            value.round().clamp(0.0, f64::from(source)) as i32
        };
        (map(x, left, w, iw), map(y, top, h, ih))
    }

    pub fn begin(&mut self, point: Point, bounds: Bounds) -> bool {
        let (x, y, w, h) = bounds;
        if self.tool.is_none()
            || self.confirm_close
            || self.saving
            || point.0 < x
            || point.1 < y
            || point.0 >= x + w
            || point.1 >= y + h
        {
            return false;
        }
        let point = self.source_point(point, bounds);
        self.cursor = Some(point);
        match self.tool {
            Some(Tool::Crop) => {
                self.crop = Some((point, point));
                self.preview = None;
            }
            Some(Tool::Pencil) => self.mark(point, point),
            None => unreachable!(),
        }
        true
    }

    pub fn drag(&mut self, point: Point, bounds: Bounds) {
        if let Some(previous) = self.cursor {
            let point = self.source_point(point, bounds);
            if point == previous {
                return;
            }
            self.cursor = Some(point);
            if let Some((_, end)) = &mut self.crop {
                *end = point;
                self.preview = None;
            } else if self.tool == Some(Tool::Pencil) {
                self.mark(previous, point);
            }
        }
    }

    fn mark(&mut self, from: Point, to: Point) {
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
        self.changed = true;
        self.preview = None;
    }

    pub fn apply(&mut self, action: Edit) -> Result<(), String> {
        self.cancel_drag();
        match action {
            Edit::Tool(tool) => {
                self.cancel_crop();
                self.tool = (self.tool != Some(tool)).then_some(tool);
            }
            Edit::Width(width) => self.width = width,
            Edit::Color(index) => self.color = index,
            Edit::ApplyCrop => {
                if let Some((x, y, w, h)) = self.crop_rect() {
                    let image = IntRect::from_xywh(x, y, w as u32, h as u32)
                        .and_then(|rect| self.pixels.clone_rect(rect))
                        .ok_or("Couldn’t crop this photo.")?;
                    self.replace(image);
                    self.tool = None;
                }
            }
            Edit::RotateLeft | Edit::RotateRight | Edit::FlipHorizontal | Edit::FlipVertical => {
                self.transform(action)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn replace(&mut self, image: Pixmap) {
        self.pixels = Arc::new(image);
        self.changed = true;
        self.crop = None;
        self.preview = None;
    }

    fn transform(&mut self, action: Edit) -> Result<(), String> {
        let (w, h) = self.size();
        let (out_w, out_h) = if matches!(action, Edit::RotateLeft | Edit::RotateRight) {
            (h, w)
        } else {
            (w, h)
        };
        let mut output = Pixmap::new(out_w, out_h).ok_or("Couldn’t transform this photo.")?;
        let source = self.pixels.pixels();
        for (i, pixel) in output.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i as u32 % out_w, i as u32 / out_w);
            let (sx, sy) = match action {
                Edit::RotateLeft => (w - 1 - y, x),
                Edit::RotateRight => (y, h - 1 - x),
                Edit::FlipHorizontal => (w - 1 - x, y),
                Edit::FlipVertical => (x, h - 1 - y),
                _ => unreachable!(),
            };
            *pixel = source[(sy * w + sx) as usize];
        }
        self.replace(output);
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
        let Some(mut preview) = Pixmap::new(pw, ph) else {
            return;
        };
        let (iw, ih) = self.size();
        let (sx, sy) = (pw as f32 / iw as f32, ph as f32 / ih as f32);
        preview.draw_pixmap(
            0,
            0,
            self.pixels.as_ref().as_ref(),
            &PixmapPaint {
                quality: FilterQuality::Bilinear,
                ..PixmapPaint::default()
            },
            Transform::from_scale(sx, sy),
            None,
        );
        if let Some((x, y, w, h)) = self.crop_rect() {
            let (x1, y1, x2, y2) = (
                x as f32 * sx,
                y as f32 * sy,
                (x + w) as f32 * sx,
                (y + h) as f32 * sy,
            );
            let mut paint = Paint::default();
            paint.set_color_rgba8(0, 0, 0, 160);
            for (left, top, right, bottom) in [
                (0.0, 0.0, pw as f32, y1),
                (0.0, y2, pw as f32, ph as f32),
                (0.0, y1, x1, y2),
                (x2, y1, pw as f32, y2),
            ] {
                if let Some(rect) = Rect::from_ltrb(left, top, right, bottom) {
                    preview.fill_rect(rect, &paint, Transform::identity(), None);
                }
            }
            if let Some(rect) = Rect::from_ltrb(x1, y1, x2, y2) {
                paint.set_color_rgba8(255, 255, 255, 255);
                preview.stroke_path(
                    &PathBuilder::from_rect(rect),
                    &paint,
                    &Stroke {
                        width: 2.0,
                        ..Stroke::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }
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

pub fn raster(mut snapshot: Snapshot) -> Result<Pixmap, String> {
    for pixel in snapshot.bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    IntSize::from_wh(snapshot.width as u32, snapshot.height as u32)
        .and_then(|size| Pixmap::from_vec(snapshot.bgra, size))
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
        let bgra = (0..w * h).flat_map(|i| [0, 0, i as u8, 255]).collect();
        Editor::new(Snapshot {
            width: w,
            height: h,
            bgra,
        })
        .unwrap()
    }

    fn red(editor: &Editor) -> Vec<u8> {
        editor.pixels.pixels().iter().map(|p| p.red()).collect()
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
        photo.cancel_drag();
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
}
