use crate::{library, state::image_path};
use std::{
    cmp::Ordering,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default)]
pub struct PanBounds {
    image: [f64; 2],
    view: [f64; 2],
    limit: [f64; 2],
}

impl PanBounds {
    pub fn from_margins(size: (i32, i32), margins: [i64; 4]) -> Self {
        let view = [f64::from(size.0.max(0)), f64::from(size.1.max(0))];
        // mpv reports negative margins when the full rendered frame extends
        // beyond the viewport. This includes rotation and the selected zoom.
        let image = [
            (view[0] - margins[0] as f64 - margins[1] as f64).max(1.0),
            (view[1] - margins[2] as f64 - margins[3] as f64).max(1.0),
        ];
        let limit = std::array::from_fn(|i| (image[i] - view[i]).max(0.0) / (2.0 * image[i]));
        Self { image, view, limit }
    }

    pub fn clamp(self, position: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| position[i].clamp(-self.limit[i], self.limit[i]))
    }

    pub fn drag(self, position: [f64; 2], delta: [f64; 2]) -> [f64; 2] {
        self.clamp(std::array::from_fn(|i| {
            position[i] + delta[i] / self.image[i].max(1.0)
        }))
    }

    pub fn can_pan(self) -> bool {
        self.limit.into_iter().any(|limit| limit > 0.0)
    }

    pub fn zoom_at(self, position: [f64; 2], cursor: [f64; 2], factor: f64) -> [f64; 2] {
        std::array::from_fn(|i| {
            let image = self.image[i].max(1.0);
            let scaled = image * factor;
            let limit = ((scaled - self.view[i]) / (scaled * 2.0)).max(0.0);
            let offset = cursor[i] - self.view[i] / 2.0;
            (position[i] + offset * (1.0 / scaled - 1.0 / image)).clamp(-limit, limit)
        })
    }
}

pub struct PhotoFolder {
    files: Vec<PathBuf>,
    pub index: usize,
    clips: HashMap<String, Vec<PathBuf>>,
}

impl PhotoFolder {
    pub fn scan(file: &str) -> Option<Self> {
        let file = PathBuf::from(library::normalize(file)?);
        let mut folder = Self::open_directory(file.parent()?).ok()?;
        folder.select(&file).then_some(folder)
    }

    pub fn open_directory(directory: &Path) -> Result<Self, String> {
        let directory = std::path::absolute(directory).map_err(|error| error.to_string())?;
        let mut files = Vec::new();
        let mut clips = HashMap::<_, Vec<_>>::new();
        for entry in fs::read_dir(&directory)
            .map_err(|error| format!("Couldn’t read the gallery folder: {error}"))?
            .flatten()
        {
            let name = entry.file_name();
            let name = Path::new(&name);
            let image = image_path(&name.to_string_lossy());
            let clip = name
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("mov"));
            if !(image || clip) {
                continue;
            }
            let path = entry.path();
            if !entry.file_type().map_or_else(
                |_| path.is_file(),
                |kind| kind.is_file() || (kind.is_symlink() && path.is_file()),
            ) {
                continue;
            }
            if image {
                files.push(path);
            } else if let Some(stem) = name.file_stem().and_then(|s| s.to_str()) {
                clips
                    .entry(stem.to_ascii_lowercase())
                    .or_default()
                    .push(path);
            }
        }
        files.sort_unstable_by(|a, b| natural_order(&name(a), &name(b)));
        if files.is_empty() {
            return Err("This folder doesn’t contain any supported photos.".into());
        }
        Ok(Self {
            files,
            index: 0,
            clips,
        })
    }

    pub fn select(&mut self, file: &Path) -> bool {
        let Some(index) = self.files.iter().position(|path| path == file).or_else(|| {
            // File names are case-insensitive on Windows and on most Macs.
            #[cfg(any(windows, target_os = "macos"))]
            if self
                .files
                .first()
                .is_some_and(|first| first.parent() == file.parent())
            {
                return self
                    .files
                    .iter()
                    .position(|path| name(path).eq_ignore_ascii_case(&name(file)));
            }
            None
        }) else {
            return false;
        };
        self.index = index;
        true
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn live_clip(&self) -> Option<&Path> {
        self.live_clip_for(self.index)
    }

    fn live_clip_for(&self, index: usize) -> Option<&Path> {
        let stem = self.files.get(index)?.file_stem()?.to_str()?;
        self.clips
            .get(&stem.to_ascii_lowercase())?
            .iter()
            // Prefer exact stem spelling, with a deterministic tie-breaker.
            .min_by_key(|path| {
                (
                    path.file_stem().and_then(|s| s.to_str()) != Some(stem),
                    *path,
                )
            })
            .map(PathBuf::as_path)
    }

    pub fn preload_paths(&self, direction: i32, gallery: bool) -> Vec<PathBuf> {
        let step = if direction < 0 { -1 } else { 1 };
        let radius = if gallery { 3 } else { 5 };
        let neighborhood = (1..=radius)
            .flat_map(|distance| [step * distance, -step * distance])
            .filter_map(|offset| self.index.checked_add_signed(offset))
            .filter(|&i| i < self.files.len())
            .collect::<Vec<_>>();
        // The current still was just read. Get the two likely next clicks
        // off disk before refilling its private copy or warming Live clips.
        // In the gallery, prioritize all six stills over the optional clips.
        let mut paths = Vec::with_capacity(neighborhood.len() * 2 + 2);
        let photos_first = if gallery { neighborhood.len() } else { 2 };
        paths.extend(
            neighborhood
                .iter()
                .take(photos_first)
                .map(|&i| self.files[i].clone()),
        );
        paths.extend(self.live_clip().map(Path::to_path_buf));
        paths.extend(
            neighborhood
                .iter()
                .skip(photos_first)
                .map(|&i| self.files[i].clone()),
        );
        paths.push(self.files[self.index].clone());
        paths.extend(
            neighborhood
                .iter()
                .filter_map(|&i| self.live_clip_for(i).map(Path::to_path_buf)),
        );
        paths
    }

    pub fn adjacent(&self, direction: i32) -> Option<&Path> {
        let index = self.index.checked_add_signed(direction as isize)?;
        self.files.get(index).map(PathBuf::as_path)
    }

    pub fn next_slide(&self) -> Option<&Path> {
        (self.files.len() > 1).then(|| self.files[(self.index + 1) % self.files.len()].as_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panning_tracks_the_drag_and_stops_at_each_crop_edge() {
        let fill = PanBounds::from_margins((800, 600), [-200, -200, 0, 0]);
        assert_eq!(fill.drag([0.0; 2], [120.0, 500.0]), [0.1, 0.0]);
        assert_eq!(fill.drag([0.0; 2], [-900.0, 500.0]), [-1.0 / 6.0, 0.0]);
        let actual = PanBounds::from_margins((800, 600), [-200, -200, -100, -100]);
        assert_eq!(actual.drag([0.0; 2], [400.0, 400.0]), [1.0 / 6.0, 0.125]);
        let fit = PanBounds::from_margins((800, 600), [0, 0, 100, 100]);
        assert_eq!(fit.drag([0.0; 2], [400.0, 400.0]), [0.0; 2]);
    }

    #[test]
    fn wheel_zoom_stays_anchored_to_the_pointer_and_never_exposes_extra_edges() {
        let fit = PanBounds::from_margins((800, 600), [0; 4]);
        let pan = fit.zoom_at([0.0; 2], [600.0, 150.0], 2.0);
        assert_eq!(pan, [-0.125, 0.125]);
        assert_eq!(fit.zoom_at(pan, [800.0, 0.0], 0.5), [0.0; 2]);
        assert!(!fit.can_pan());
    }

    #[test]
    fn scans_image_siblings_and_matches_only_same_stem_movs() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for name in [
            "IMG_2.jpg",
            "IMG_3.HEIC",
            "IMG_10.qoi",
            "img_3.MoV",
            "IMG_2.mp4",
            "other.mov",
        ] {
            fs::write(dir.join(name), []).unwrap();
        }
        fs::create_dir(dir.join("not-a-file.png")).unwrap();
        let still = dir.join("IMG_3.HEIC");
        let mut folder = PhotoFolder::scan(still.to_str().unwrap()).unwrap();
        assert_eq!(folder.files().len(), 3);
        assert_eq!(folder.index, 1);
        assert_eq!(folder.adjacent(-1), Some(dir.join("IMG_2.jpg").as_path()));
        assert_eq!(folder.adjacent(1), Some(dir.join("IMG_10.qoi").as_path()));
        assert_eq!(folder.live_clip(), Some(dir.join("img_3.MoV").as_path()));
        assert!(folder.select(&dir.join("IMG_2.jpg")));
        assert!(folder.live_clip().is_none());
        assert!(folder.adjacent(-1).is_none());
    }

    #[test]
    fn preloads_five_on_each_side_and_their_live_clips() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for i in 0..15 {
            fs::write(dir.join(format!("Shot {i}.jpg")), []).unwrap();
            fs::write(dir.join(format!("Shot {i}.MOV")), []).unwrap();
        }
        let mut folder = PhotoFolder::scan(dir.join("Shot 7.jpg").to_str().unwrap()).unwrap();
        let paths = folder.preload_paths(1, false);
        assert_eq!(paths.len(), 22);
        assert_eq!(paths[0], dir.join("Shot 8.jpg"));
        assert_eq!(paths[1], dir.join("Shot 6.jpg"));
        assert_eq!(paths[2], dir.join("Shot 7.MOV"));
        assert_eq!(folder.preload_paths(-1, false)[0], dir.join("Shot 6.jpg"));
        for i in 0..15 {
            let expected = (2..=12).contains(&i);
            assert_eq!(paths.contains(&dir.join(format!("Shot {i}.jpg"))), expected);
            assert_eq!(paths.contains(&dir.join(format!("Shot {i}.MOV"))), expected);
        }
        assert!(folder.select(&dir.join("Shot 0.jpg")));
        assert_eq!(folder.preload_paths(1, false).len(), 12);
        assert_eq!(folder.next_slide(), Some(dir.join("Shot 1.jpg").as_path()));
        assert!(folder.select(&dir.join("Shot 14.jpg")));
        assert_eq!(folder.next_slide(), Some(dir.join("Shot 0.jpg").as_path()));
    }

    #[test]
    fn reads_three_originals_on_each_side_before_the_gallery_live_clips() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..9 {
            fs::write(dir.path().join(format!("Shot {i}.jpg")), []).unwrap();
            fs::write(dir.path().join(format!("Shot {i}.mov")), []).unwrap();
        }
        let folder = PhotoFolder::scan(dir.path().join("Shot 4.jpg").to_str().unwrap()).unwrap();
        let paths = folder.preload_paths(-1, true);
        assert_eq!(
            paths[..7],
            [
                "Shot 3.jpg",
                "Shot 5.jpg",
                "Shot 2.jpg",
                "Shot 6.jpg",
                "Shot 1.jpg",
                "Shot 7.jpg",
                "Shot 4.mov",
            ]
            .map(|name| dir.path().join(name))
        );
        assert_eq!(paths.len(), 14);
    }

    #[test]
    fn natural_order_keeps_case_insensitive_chunks_and_numeric_ties() {
        let mut files = [
            "é2.jpg",
            "É10.jpg",
            "a10.jpg",
            "A2.jpg",
            "a0002.jpg",
            "a2.jpg",
        ];
        files.sort_unstable_by(|a, b| natural_order(a, b));
        assert_eq!(
            files,
            [
                "A2.jpg",
                "a0002.jpg",
                "a2.jpg",
                "a10.jpg",
                "é2.jpg",
                "É10.jpg"
            ]
        );
        assert_eq!(natural_order("a", "a1"), Ordering::Less);
        assert_eq!(natural_order("a1", "a"), Ordering::Greater);
    }
}

fn name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

pub fn natural_order(a: &str, b: &str) -> Ordering {
    fn part<'a>(tail: &mut &'a str) -> (&'a str, bool) {
        let numeric = tail.as_bytes()[0].is_ascii_digit();
        // Non-ASCII bytes are never digits, so this is a UTF-8 boundary.
        let end = tail
            .bytes()
            .position(|c| c.is_ascii_digit() != numeric)
            .unwrap_or(tail.len());
        let (part, rest) = tail.split_at(end);
        *tail = rest;
        (part, numeric)
    }
    let (mut left, mut right) = (a, b);
    while !left.is_empty() && !right.is_empty() {
        let (one, num_a) = part(&mut left);
        let (two, num_b) = part(&mut right);
        let order = if num_a && num_b {
            let (one, two) = (one.trim_start_matches('0'), two.trim_start_matches('0'));
            one.len().cmp(&two.len()).then_with(|| one.cmp(two))
        } else if one.is_ascii() && two.is_ascii() {
            one.bytes()
                .map(|b| b.to_ascii_lowercase())
                .cmp(two.bytes().map(|b| b.to_ascii_lowercase()))
        } else {
            one.to_lowercase().cmp(&two.to_lowercase())
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.is_empty()
        .cmp(&right.is_empty())
        .reverse()
        .then_with(|| a.cmp(b))
}
