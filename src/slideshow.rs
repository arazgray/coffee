use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TIMES: [u16; 8] = [1, 2, 3, 5, 10, 15, 30, 60];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Transition {
    #[default]
    Fade,
    Slide,
    None,
}

impl Transition {
    pub const ALL: [Self; 3] = [Self::Fade, Self::Slide, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fade => "Fade",
            Self::Slide => "Slide",
            Self::None => "None",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub transition: Transition,
    pub seconds: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            transition: Transition::Fade,
            seconds: 5,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        settings_path().map_or_else(Self::default, |path| Self::read(&path))
    }

    fn read(path: &Path) -> Self {
        let mut settings: Self = fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if !TIMES.contains(&settings.seconds) {
            settings.seconds = Self::default().seconds;
        }
        settings
    }

    pub fn save(self) -> io::Result<()> {
        settings_path().map_or(Ok(()), |path| self.write(&path))
    }

    fn write(self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("No settings directory"))?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, &self)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn interval(self) -> Duration {
        Duration::from_secs(u64::from(self.seconds))
    }
}

fn settings_path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    #[cfg(target_os = "macos")]
    let config = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(windows)]
    let config = PathBuf::from(env::var_os("APPDATA")?);
    Some(config.join("coffee").join("slideshow.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_invalid_duration_uses_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coffee").join("slideshow.json");
        assert_eq!(Settings::read(&path), Settings::default());
        let chosen = Settings {
            transition: Transition::Slide,
            seconds: 3,
        };
        chosen.write(&path).unwrap();
        assert_eq!(Settings::read(&path), chosen);
        Settings {
            transition: Transition::Slide,
            seconds: 0,
        }
        .write(&path)
        .unwrap();
        assert_eq!(
            Settings::read(&path),
            Settings {
                transition: Transition::Slide,
                seconds: 5
            }
        );
    }
}
