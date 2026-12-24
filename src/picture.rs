use crate::{engine::Engine, state::Step};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const LIMIT: i16 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Brightness,
    Contrast,
}

impl Control {
    pub const ALL: [Self; 2] = [Self::Brightness, Self::Contrast];

    pub fn label(self) -> &'static str {
        match self {
            Self::Brightness => "Brightness",
            Self::Contrast => "Contrast",
        }
    }

    fn property(self) -> &'static str {
        match self {
            Self::Brightness => "brightness",
            Self::Contrast => "contrast",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    brightness: i16,
    contrast: i16,
}

impl Settings {
    pub fn value(self, control: Control) -> i16 {
        match control {
            Control::Brightness => self.brightness,
            Control::Contrast => self.contrast,
        }
    }

    pub fn step(self, control: Control, step: Step) -> Option<Self> {
        let value = self.value(control);
        let delta = match step {
            Step::Decrease => -5,
            Step::Increase => 5,
        };
        let next = (value + delta).clamp(-LIMIT, LIMIT);
        (next != value).then(|| match control {
            Control::Brightness => Self {
                brightness: next,
                ..self
            },
            Control::Contrast => Self {
                contrast: next,
                ..self
            },
        })
    }

    pub fn apply(self, previous: Self, mpv: &Engine) -> Result<(), String> {
        for control in Control::ALL {
            let value = self.value(control);
            if value != previous.value(control) {
                mpv.set(control.property(), &value.to_string())?;
            }
        }
        Ok(())
    }

    pub fn load() -> Self {
        path().map_or_else(Self::default, |path| Self::read(&path))
    }

    fn read(path: &Path) -> Self {
        let settings: Self = fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self {
            brightness: settings.brightness.clamp(-LIMIT, LIMIT),
            contrast: settings.contrast.clamp(-LIMIT, LIMIT),
        }
    }

    pub fn save(self) -> io::Result<()> {
        path().map_or(Ok(()), |path| self.write(&path))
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
}

fn path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    #[cfg(target_os = "macos")]
    let base = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(windows)]
    let base = PathBuf::from(env::var_os("APPDATA")?);
    Some(base.join("coffee").join("picture.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjusts_each_control_independently_and_stops_at_the_limits() {
        let neutral = Settings::default();
        let brighter = neutral.step(Control::Brightness, Step::Increase).unwrap();
        assert_eq!(brighter.value(Control::Brightness), 5);
        let darker = brighter.step(Control::Contrast, Step::Decrease).unwrap();
        assert_eq!(darker.value(Control::Contrast), -5);
        assert_eq!(darker.value(Control::Brightness), 5);
        assert!(
            Settings {
                brightness: 100,
                contrast: -100
            }
            .step(Control::Brightness, Step::Increase)
            .is_none()
        );
    }

    #[test]
    fn persists_values_and_defaults_safely() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coffee/picture.json");
        assert_eq!(Settings::read(&path), Settings::default());
        let settings = Settings {
            brightness: -25,
            contrast: 50,
        };
        settings.write(&path).unwrap();
        assert_eq!(Settings::read(&path), settings);
        fs::write(&path, br#"{"brightness":999,"contrast":-999}"#).unwrap();
        assert_eq!(
            Settings::read(&path),
            Settings {
                brightness: 100,
                contrast: -100
            }
        );
        fs::write(&path, b"broken").unwrap();
        assert_eq!(Settings::read(&path), Settings::default());
    }
}
