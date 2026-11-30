use crate::{library, state::is_stream};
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

#[derive(Deserialize, Serialize)]
struct Bookmark {
    source: String,
    seconds: f64,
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
}

impl Watch {
    pub fn offer(&self, position: f64, duration: f64) -> Option<f64> {
        self.resume
            .filter(|&seconds| position < seconds && seconds < duration)
    }

    pub fn reached(&mut self, position: f64) {
        if self.resume.is_some_and(|seconds| position >= seconds) {
            self.dismiss();
        }
    }

    pub fn dismiss(&mut self) {
        self.resume = None;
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
            valid_source(&mark.source) && mark.seconds.is_finite() && mark.seconds >= 1.0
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

    pub fn watch(&mut self, input: &str) -> Option<Watch> {
        if !valid_source(input) {
            return None;
        }
        let source = library::normalize(input)?;
        if !valid_source(&source) {
            return None;
        }
        let source = if is_stream(&source) {
            if self.data.streams.first() != Some(&source) {
                self.data.streams.retain(|url| *url != source);
                self.data.streams.insert(0, source.clone());
                self.data.streams.truncate(RECENT_LIMIT);
                self.dirty = true;
            }
            source
        } else {
            // A file URI, a relative path, or a symlink should find the same bookmark.
            fs::canonicalize(&source)
                .ok()
                .and_then(|path| path.into_os_string().into_string().ok())
                .unwrap_or(source)
        };
        if !valid_source(&source) {
            return None;
        }
        let resume = self
            .data
            .positions
            .iter()
            .find(|mark| mark.source == source)
            .map(|mark| mark.seconds);
        Some(Watch { source, resume })
    }

    pub fn checkpoint(&mut self, watch: &Watch, position: f64, duration: f64) {
        if !position.is_finite() || !duration.is_finite() || position >= duration {
            return;
        }
        if position < 1.0 {
            // Don't erase an existing bookmark just by opening and immediately closing.
            if watch.resume.is_none() {
                self.finish(watch);
            }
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
            },
        );
        self.data.positions.truncate(POSITION_LIMIT);
        self.dirty = true;
    }

    pub fn finish(&mut self, watch: &Watch) {
        let len = self.data.positions.len();
        self.data
            .positions
            .retain(|mark| mark.source != watch.source);
        self.dirty |= len != self.data.positions.len();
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
        assert_eq!(local.offer(0.0, 30.0), Some(12.25));
        assert_eq!(local.offer(0.0, 10.0), None);
        history.checkpoint(&local, 0.1, 30.0);
        assert_eq!(
            history.watch(uri.as_str()).unwrap().offer(0.0, 30.0),
            Some(12.25)
        );
        let stream = history.watch(remote).unwrap();
        assert_eq!(stream.offer(0.0, 30.0), Some(21.5));
        history.finish(&stream);
        assert_eq!(history.watch(remote).unwrap().offer(0.0, 30.0), None);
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
