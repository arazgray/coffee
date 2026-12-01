use crate::{
    library,
    state::{display_name, is_stream},
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
};

const RECENT_LIMIT: usize = 8;
const POSITION_LIMIT: usize = 500;
const MAX_SOURCE_LEN: usize = 8192;
const MAX_STATE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Data {
    streams: Vec<String>,
    positions: Vec<Bookmark>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Bookmark {
    pub source: String,
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

impl Bookmark {
    pub fn label(&self) -> String {
        self.title.clone().unwrap_or_else(|| {
            if is_stream(&self.source) {
                display_name(&stream_label(&self.source))
            } else {
                display_name(&self.source)
            }
        })
    }
}

#[derive(Default)]
pub struct History {
    file: Option<PathBuf>,
    data: Data,
    dirty: bool,
}

pub struct Watch {
    source: String,
    resume: Option<f64>,
    title: Option<String>,
    arriving: Option<f64>,
}

impl Watch {
    pub fn offer(&self, duration: f64) -> Option<f64> {
        self.resume.filter(|&seconds| seconds < duration)
    }

    pub fn awaiting_choice(&self) -> bool {
        self.resume.is_some()
    }

    pub fn arriving(&self) -> bool {
        self.arriving.is_some()
    }

    pub fn choose(&mut self, position: Option<f64>) {
        self.resume = None;
        self.arriving = position;
    }

    pub fn settled(&mut self, position: f64) {
        if self
            .arriving
            .is_some_and(|target| (target - position).abs() <= 1.0)
        {
            self.arriving = None;
        }
    }

    pub fn title(&mut self, title: &str) {
        // Stream metadata sometimes contains the full, credentialed URL.
        if !is_stream(&self.source) && !title.is_empty() {
            self.title = Some(
                title
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(160)
                    .collect(),
            );
        }
    }
}

impl History {
    pub fn open() -> Self {
        state_path().map_or_else(Self::default, Self::read)
    }

    fn read(file: PathBuf) -> Self {
        let data = (|| {
            let mut bytes = Vec::new();
            fs::File::open(&file)
                .ok()?
                .take(MAX_STATE_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            (bytes.len() as u64 <= MAX_STATE_BYTES)
                .then(|| serde_json::from_slice::<Data>(&bytes).ok())
                .flatten()
        })();
        let mut data = data.unwrap_or_default();
        data.streams
            .retain(|url| valid_source(url) && is_stream(url) && library::normalize(url).is_some());
        data.streams.truncate(RECENT_LIMIT);
        data.positions.retain(|mark| {
            valid_source(&mark.source)
                && mark.seconds.is_finite()
                && mark.seconds >= 1.0
                && library::normalize(&mark.source).is_some()
        });
        data.positions.truncate(POSITION_LIMIT);
        Self {
            file: Some(file),
            data,
            dirty: false,
        }
    }

    pub fn streams(&self) -> &[String] {
        &self.data.streams
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.data.positions
    }

    pub fn remove(&mut self, source: &str) {
        let len = self.data.positions.len();
        self.data.positions.retain(|mark| mark.source != source);
        self.dirty |= len != self.data.positions.len();
    }

    pub fn relocate(&mut self, source: &str, replacement: &str) -> Option<String> {
        let source = source_key(source)?;
        let replacement = source_key(replacement)?;
        if replacement == source {
            return self
                .data
                .positions
                .iter()
                .any(|mark| mark.source == source)
                .then_some(replacement);
        }
        if let Some(mut mark) = self
            .data
            .positions
            .iter()
            .find(|mark| mark.source == source)
            .cloned()
        {
            self.remove(&source);
            self.remove(&replacement);
            mark.source.clone_from(&replacement);
            mark.title = None;
            self.data.positions.insert(0, mark);
            self.dirty = true;
            return Some(replacement);
        }
        None
    }

    pub fn watch(&mut self, input: &str) -> Option<Watch> {
        let source = source_key(input)?;
        if is_stream(&source) {
            if self.data.streams.first() != Some(&source) {
                self.data.streams.retain(|url| *url != source);
                self.data.streams.insert(0, source.clone());
                self.data.streams.truncate(RECENT_LIMIT);
                self.dirty = true;
            }
        }
        let resume = self
            .data
            .positions
            .iter()
            .find(|mark| mark.source == source)
            .map(|mark| mark.seconds);
        Some(Watch {
            source,
            resume,
            title: None,
            arriving: None,
        })
    }

    pub fn checkpoint(&mut self, watch: &Watch, position: f64, duration: f64) {
        if watch.awaiting_choice()
            || watch.arriving.is_some()
            || !position.is_finite()
            || !duration.is_finite()
            || position >= duration
        {
            return;
        }
        if position < 1.0 {
            return;
        }
        if self
            .data
            .positions
            .first()
            .is_some_and(|mark| mark.source == watch.source && mark.seconds == position)
        {
            return;
        }
        self.finish(watch);
        self.data.positions.insert(
            0,
            Bookmark {
                source: watch.source.clone(),
                seconds: position,
                duration: Some(duration),
                title: watch.title.clone(),
            },
        );
        self.data.positions.truncate(POSITION_LIMIT);
        self.dirty = true;
    }

    pub fn finish(&mut self, watch: &Watch) {
        self.remove(&watch.source);
    }

    pub fn start_over(&mut self, watch: &mut Watch) {
        self.finish(watch);
        watch.choose(None);
    }

    pub fn flush(&mut self) -> io::Result<()> {
        let Some(file) = self.file.as_ref().filter(|_| self.dirty) else {
            return Ok(());
        };
        let dir = file
            .parent()
            .ok_or_else(|| io::Error::other("No state directory"))?;
        fs::create_dir_all(dir)?;
        // tempfile creates a private file on Unix; rename preserves its mode.
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(staged.as_file_mut(), &self.data)?;
        staged.flush()?;
        staged.persist(file)?;
        self.dirty = false;
        Ok(())
    }
}

fn source_key(input: &str) -> Option<String> {
    if !valid_source(input) {
        return None;
    }
    let source = library::normalize(input)?;
    let source = if is_stream(&source) {
        source
    } else {
        // File URIs, relative paths and symlinks share a bookmark.
        fs::canonicalize(&source)
            .ok()
            .and_then(|path| path.into_os_string().into_string().ok())
            .unwrap_or(source)
    };
    valid_source(&source).then_some(source)
}

fn valid_source(source: &str) -> bool {
    !source.is_empty() && source.len() <= MAX_SOURCE_LEN && !source.contains('\0')
}

fn state_path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
    #[cfg(target_os = "macos")]
    let base = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(windows)]
    let base = PathBuf::from(env::var_os("LOCALAPPDATA")?);
    Some(base.join("coffee").join("playback-history.json"))
}

pub fn stream_label(input: &str) -> String {
    let Ok(mut url) = url::Url::parse(input) else {
        return String::new();
    };
    // The full URL is kept for reopening, but tokens and credentials don't
    // need to be exposed in the visible history list.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_recent_streams_in_order_and_deduplicates_normalized_urls() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.json");
        let mut history = History::read(file.clone());
        for i in 0..12 {
            history.watch(&format!("https://example.org/{i}")).unwrap();
        }
        let url = "https://example.org/7";
        history.watch("https://EXAMPLE.org:443/7").unwrap();
        assert_eq!(history.streams().len(), RECENT_LIMIT);
        assert_eq!(&history.streams()[..2], &[url, "https://example.org/11"]);
        assert_eq!(
            history
                .streams()
                .iter()
                .filter(|entry| *entry == url)
                .count(),
            1
        );
        history.flush().unwrap();
        assert_eq!(History::read(file).streams(), history.streams());
    }

    #[test]
    fn remembers_positions_per_source_and_removes_completed_media() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.json");
        let local = dir.path().join("Clip with spaces.mp4");
        fs::write(&local, "").unwrap();
        let uri = url::Url::from_file_path(&local).unwrap();
        let remote = "https://example.org/a.mp4?auth=private";
        let mut history = History::read(file.clone());
        let watch = history.watch(uri.as_str()).unwrap();
        history.checkpoint(&watch, 12.25, 30.0);
        let watch = history.watch(remote).unwrap();
        history.checkpoint(&watch, 21.5, 30.0);
        history.flush().unwrap();
        let mut history = History::read(file);
        let local = history.watch(local.to_str().unwrap()).unwrap();
        assert_eq!(local.offer(30.0), Some(12.25));
        assert_eq!(local.offer(10.0), None);
        history.checkpoint(&local, 0.1, 30.0);
        assert_eq!(
            history.watch(uri.as_str()).unwrap().offer(30.0),
            Some(12.25)
        );
        let stream = history.watch(remote).unwrap();
        assert_eq!(stream.offer(30.0), Some(21.5));
        history.finish(&stream);
        assert_eq!(history.watch(remote).unwrap().offer(30.0), None);
    }

    #[test]
    fn unresolved_resume_cannot_overwrite_a_bookmark_and_relink_moves_it() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.mkv");
        let moved = dir.path().join("moved.mkv");
        let file = dir.path().join("history.json");
        let mut history = History::read(file.clone());
        let original = original.to_str().unwrap();
        let moved = moved.to_str().unwrap();
        let watch = history.watch(original).unwrap();
        history.checkpoint(&watch, 20.0, 30.0);
        history.flush().unwrap();
        let mut history = History::read(file);
        let mut watch = history.watch(original).unwrap();
        history.checkpoint(&watch, 4.0, 30.0);
        assert_eq!(history.bookmarks()[0].seconds, 20.0);
        watch.choose(Some(20.0));
        history.checkpoint(&watch, 4.0, 30.0);
        assert_eq!(history.bookmarks()[0].seconds, 20.0);
        watch.settled(20.0);
        history.checkpoint(&watch, 21.0, 30.0);
        assert_eq!(history.bookmarks()[0].seconds, 21.0);
        assert_eq!(history.relocate(original, moved).as_deref(), Some(moved));
        assert_eq!(history.bookmarks()[0].source, moved);
        assert_eq!(history.bookmarks()[0].duration, Some(30.0));
        let mut watch = history.watch(moved).unwrap();
        history.start_over(&mut watch);
        assert!(history.bookmarks().is_empty());
    }

    #[test]
    fn tolerates_corrupt_state_and_hides_url_secrets_in_labels() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.json");
        fs::write(&file, "{broken json").unwrap();
        let mut history = History::read(file.clone());
        let url = "https://user:password@example.org/live.m3u8?token=private#anchor";
        history.watch(url).unwrap();
        history.flush().unwrap();
        assert_eq!(History::read(file).streams(), &[url]);
        assert_eq!(stream_label(url), "https://example.org/live.m3u8");
    }
}
