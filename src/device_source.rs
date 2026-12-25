//! Explicit local device inputs. These are never imported as playlist URLs.
use std::path::Path;

pub struct Source<'a> {
    pub kind: &'static str,
    pub target: &'a str,
    pub device: Option<&'a str>,
}

impl<'a> Source<'a> {
    pub fn parse(input: &'a str) -> Option<Self> {
        let (scheme, target) = input.split_once("://")?;
        if input.len() > 4096 || input.chars().any(char::is_control) {
            return None;
        }
        let kind = match scheme {
            "dvd" | "dvdnav" => "dvd",
            "bd" | "bluray" => "bd",
            "cdda" => "cdda",
            "vcd" | "svcd" => "vcd",
            "dvb" if cfg!(target_os = "linux") => "dvb",
            "av" => "av",
            _ => return None,
        };
        let (target, device) = match kind {
            "dvd" | "bd" => {
                let title = if kind == "bd"
                    && let Some(playlist) = target.strip_prefix("mpls/")
                {
                    5 + playlist.bytes().take_while(u8::is_ascii_digit).count()
                } else {
                    target.find('/').unwrap_or(target.len())
                };
                let (title, source) = target.split_at(title);
                if !(matches!(title, "" | "menu" | "longest" | "first")
                    || title.parse::<u32>().is_ok()
                    || kind == "bd"
                        && title
                            .strip_prefix("mpls/")
                            .is_some_and(|id| id.parse::<u32>().is_ok()))
                {
                    return None;
                }
                (title, local_device(source)?)
            }
            "cdda" => ("", local_device(target)?),
            "vcd" => {
                let (track, path) = target.split_at(target.find('/').unwrap_or(target.len()));
                if !track.is_empty() && !matches!(track.parse::<u8>(), Ok(1..=98)) {
                    return None;
                }
                (track, local_device(path)?)
            }
            "dvb" => {
                if target.is_empty() || target.contains(['/', '?', '#']) {
                    return None;
                }
                (target, None)
            }
            "av" => {
                let (backend, name) = target.split_once(':')?;
                if !capture(backend, name) {
                    return None;
                }
                (target, None)
            }
            _ => unreachable!(),
        };
        Some(Self {
            kind,
            target,
            device,
        })
    }

    pub fn url(&self) -> String {
        let device = self.device.map_or(String::new(), |path| {
            if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("/{path}")
            }
        });
        format!("{}://{}{device}", self.kind, self.target)
    }

    pub fn runtime(&self) -> (&'static str, Option<&'static str>) {
        match self.kind {
            "dvd" => ("dvd", Some("dvd-device")),
            "bd" => ("bd", Some("bluray-device")),
            "cdda" => ("cdda", Some("cdda-device")),
            "dvb" => ("dvb", None),
            _ => ("av", None),
        }
    }

    pub fn optical_menu(&self) -> bool {
        matches!(self.kind, "dvd" | "bd")
    }
}

fn local_device(source: &str) -> Option<Option<&str>> {
    if source.is_empty() {
        return Some(None);
    }
    #[cfg(windows)]
    let source = source.strip_prefix('/').unwrap_or(source);
    (Path::new(source).is_absolute() && !source.contains("://")).then_some(Some(source))
}

fn capture(backend: &str, name: &str) -> bool {
    match backend {
        "v4l2" if cfg!(target_os = "linux") => name
            .strip_prefix("/dev/video")
            .is_some_and(|index| index.parse::<u16>().is_ok()),
        "alsa" if cfg!(target_os = "linux") => {
            name == "default"
                || ["hw:", "plughw:"].iter().any(|prefix| {
                    name.strip_prefix(prefix).is_some_and(|device| {
                        let mut parts = device.split(',');
                        parts.next().is_some_and(|part| part.parse::<u16>().is_ok())
                            && parts.next().is_some_and(|part| part.parse::<u16>().is_ok())
                            && parts.next().is_none()
                    })
                })
        }
        "avfoundation" if cfg!(target_os = "macos") => {
            let index =
                |value: &str| matches!(value, "default" | "none") || value.parse::<u16>().is_ok();
            name.split_once(':').is_some_and(|(video, audio)| {
                index(video) && index(audio) && (video != "none" || audio != "none")
            })
        }
        "dshow" if cfg!(windows) => name
            .strip_prefix("video=")
            .or_else(|| name.strip_prefix("audio="))
            .is_some_and(|device| !device.trim().is_empty()),
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn restricts_local_device_inputs() {
    assert_eq!(Source::parse("dvdnav://menu").unwrap().url(), "dvd://menu");
    assert_eq!(
        Source::parse("bd://mpls/00200").unwrap().target,
        "mpls/00200"
    );
    assert_eq!(Source::parse("cdda://").unwrap().device, None);
    for value in [
        "dvd://menu/https://host/disc.iso",
        "dvd://menu\n",
        "bd://not-a-title",
        "av://lavfi:testsrc",
        "av://v4l2:/tmp/camera",
        "av://concat:something",
    ] {
        assert!(Source::parse(value).is_none(), "{value}");
    }
    #[cfg(target_os = "linux")]
    {
        let disc = Source::parse("dvd://menu/home/user/My DVD.iso").unwrap();
        assert_eq!(disc.device, Some("/home/user/My DVD.iso"));
        assert_eq!(disc.url(), "dvd://menu/home/user/My DVD.iso");
        assert!(Source::parse("av://v4l2:/dev/video1").is_some());
        assert!(Source::parse("av://alsa:hw:1,0").is_some());
        assert!(Source::parse("dvb://2@Local HD").is_some());
    }
}
