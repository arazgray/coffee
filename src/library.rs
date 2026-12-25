use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use url::Url;

const MAX_PLAYLIST_BYTES: u64 = 2 * 1024 * 1024;
const XSPF: &str = "http://xspf.org/ns/0/";
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const PLIST_DTD: [&str; 2] = [
    r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
    r#"<!DOCTYPE plist PUBLIC "-//Apple Computer//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
];

#[derive(Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub files: Vec<String>,
    pub current: usize,
}

pub fn stream_scheme(input: &str) -> Option<&str> {
    let (scheme, _) = input.split_once("://")?;
    [
        "http", "https", "rtsp", "rtsps", "rtp", "udp", "rtmp", "rtmps", "srt", "rist", "ftp",
        "sftp", "mms", "mmsh", "mmst", "smb", "nfs",
    ]
    .into_iter()
    .find(|candidate| scheme.eq_ignore_ascii_case(candidate))
}

pub fn normalize_stream(input: &str) -> Option<String> {
    let scheme = stream_scheme(input)?;
    if input.bytes().any(|ch| ch.is_ascii_control()) {
        return None;
    }
    let raw_transport = matches!(scheme, "udp" | "rtp" | "srt" | "rist");
    // `udp://@group:port` is VLC's listen syntax. FFmpeg expects the group
    // itself in the host; an empty `@` does not represent credentials.
    let (_, address) = input.split_once("://")?;
    let input = match scheme {
        "udp" | "rtp" => format!(
            "{scheme}://{}",
            address.strip_prefix('@').unwrap_or(address),
        ),
        // url treats these as non-special schemes: normalize mixed case
        // before handing them to libmpv's protocol dispatch.
        "ftp" | "sftp" | "mms" | "mmsh" | "mmst" | "smb" | "nfs" => {
            format!("{scheme}://{address}")
        }
        _ => input.to_owned(),
    };
    let url = Url::parse(&input).ok()?;
    if url.host_str().is_none_or(str::is_empty) || url.port() == Some(0) {
        return None;
    }
    if raw_transport
        && (url.port().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(url.path(), "" | "/"))
    {
        return None;
    }
    if matches!(scheme, "ftp" | "sftp" | "mms" | "mmsh" | "mmst")
        && (matches!(url.path(), "" | "/") || url.password().is_some())
    {
        // Direct media URLs, not directory browsers. Don't put passwords in
        // new URL types that can appear in stream history or a playlist.
        return None;
    }
    if scheme == "sftp" && (url.query().is_some() || url.fragment().is_some()) {
        return None;
    }
    if matches!(scheme, "smb" | "nfs")
        && (url.path_segments()?.filter(|part| !part.is_empty()).count() < 2
            || url.path().ends_with('/')
            || !url.username().is_empty()
            || url.password().is_some()
            || (scheme == "nfs" && url.port().is_some())
            || url.fragment().is_some()
            || (scheme == "smb" && url.query().is_some())
            || url.query_pairs().any(|(key, value)| match key.as_ref() {
                "version" => !matches!(value.as_ref(), "3" | "4"),
                "nfsport" | "mountport" => !matches!(value.parse::<u16>(), Ok(1..=65535)),
                _ => true,
            }))
    {
        return None;
    }
    Some(url.into())
}

pub fn normalize(input: &str) -> Option<String> {
    if input.is_empty() || input.contains('\0') {
        return None;
    }
    let path = Path::new(input);
    if path.is_absolute() {
        return Some(path.to_string_lossy().into_owned());
    }
    if stream_scheme(input).is_some() {
        return normalize_stream(input);
    }
    if let Some(source) = crate::device_source::Source::parse(input) {
        return Some(source.url());
    }
    if let Ok(url) = Url::parse(input) {
        match url.scheme() {
            "file" => {
                return url
                    .to_file_path()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned());
            }
            _ => return None,
        }
    }
    if input.contains("://") {
        return None;
    }
    let absolute = std::env::current_dir().ok()?.join(path);
    Some(absolute.to_string_lossy().into_owned())
}

pub fn read_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(std::io::Error::other(
            "not a regular file, or larger than the input limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("larger than the input limit"));
    }
    Ok(bytes)
}

pub fn load(path: &Path) -> Result<Playlist, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a playlist file.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PLAYLIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_PLAYLIST_BYTES {
        return Err("That playlist is larger than 2 MiB".into());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "The playlist must be UTF-8.")?
        .trim_start_matches('\u{feff}');
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let xspf = extension.eq_ignore_ascii_case("xspf");
    let mut result: Playlist = if xspf {
        Playlist {
            files: load_xspf(text, path)?,
            current: 0,
        }
    } else if extension.eq_ignore_ascii_case("pls") {
        Playlist {
            files: load_pls(text)?,
            current: 0,
        }
    } else if ["asx", "wpl", "smil", "b4s", "qtl", "xml"]
        .iter()
        .any(|suffix| extension.eq_ignore_ascii_case(suffix))
    {
        Playlist {
            files: load_xml_references(text, extension)?,
            current: 0,
        }
    } else if text.trim().starts_with('{') {
        serde_json::from_str(text).map_err(|e| format!("Invalid playlist: {e}"))?
    } else {
        Playlist {
            files: text
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                .map(str::to_owned)
                .collect(),
            current: 0,
        }
    };
    if !xspf {
        let directory = path.parent().unwrap_or(Path::new("."));
        let mut current = 0;
        result.files = result
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                if crate::device_source::Source::parse(entry).is_some() {
                    return None;
                }
                let normalized = if Url::parse(entry).is_ok() || Path::new(entry).is_absolute() {
                    normalize(entry)
                } else {
                    directory.join(entry).to_str().and_then(normalize)
                }?;
                if index < result.current {
                    current += 1;
                }
                Some(normalized)
            })
            .collect();
        result.current = current;
    }
    if result.files.is_empty() {
        return Err("This playlist contains no playable paths or URLs".into());
    }
    result.current = result.current.min(result.files.len() - 1);
    Ok(result)
}

fn load_xml_references(text: &str, extension: &str) -> Result<Vec<String>, String> {
    let name = extension.to_ascii_lowercase();
    let options = roxmltree::ParsingOptions {
        nodes_limit: 100_000,
        ..Default::default()
    };
    let plist;
    let text = if name == "xml"
        && let Some(index) = text.find("<!DOCTYPE")
        && let Some(dtd) = PLIST_DTD
            .iter()
            .find(|&&dtd| text[index..].starts_with(dtd))
    {
        // The two stock iTunes prologs are inert. Keep DTD and entity
        // processing disabled for the XML parser, including other plists.
        plist = [&text[..index], &text[index + dtd.len()..]].concat();
        &plist
    } else {
        text
    };
    let document = roxmltree::Document::parse_with_options(text, options)
        .map_err(|error| format!("Invalid {name} playlist: {error}"))?;
    let root = document.root_element();
    let is = |node: roxmltree::Node<'_, '_>, tag| {
        node.is_element() && node.tag_name().name().eq_ignore_ascii_case(tag)
    };
    let kind = match name.as_str() {
        "asx" => "asx",
        "b4s" => "WinampXML",
        "qtl" => "embed",
        "xml" => "plist",
        _ => "smil",
    };
    if !is(root, kind) {
        return Err(format!("Invalid {name} playlist: unexpected root element."));
    }
    let attribute = |node: roxmltree::Node<'_, '_>, attr| {
        node.attributes()
            .find(|a| a.name().eq_ignore_ascii_case(attr))
            .map(|a| a.value().trim())
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    };
    if name == "asx" {
        return Ok(root
            .children()
            .filter(|&n| is(n, "entry"))
            .filter_map(|entry| {
                entry
                    .children()
                    .filter(|&n| is(n, "ref"))
                    .find_map(|n| attribute(n, "href"))
            })
            .collect());
    }
    if name == "b4s" {
        return Ok(root
            .children()
            .filter(|&node| is(node, "playlist"))
            .flat_map(|node| node.children())
            .filter(|&node| is(node, "entry"))
            .filter_map(|node| attribute(node, "playstring"))
            .collect());
    }
    if name == "qtl" {
        return Ok(attribute(root, "src").into_iter().collect());
    }
    if name == "xml" {
        let tracks = root
            .children()
            .find(|&node| is(node, "dict"))
            .and_then(|dict| plist_value(dict, "Tracks"))
            .filter(|&node| is(node, "dict"))
            .ok_or("Expected the Tracks dictionary in an iTunes library export.")?;
        return Ok(tracks
            .children()
            .filter(|&node| is(node, "dict"))
            .filter_map(|node| plist_value(node, "Location"))
            .filter(|&node| is(node, "string"))
            .filter_map(|node| node.text().map(str::trim))
            .filter(|location| !location.is_empty())
            .map(str::to_owned)
            .collect());
    }
    Ok(root
        .children()
        .filter(|&n| is(n, "body"))
        .flat_map(|body| body.descendants())
        .filter(|&n| is(n, "media") || is(n, "audio") || is(n, "video"))
        .filter_map(|n| attribute(n, "src"))
        .collect())
}

fn plist_value<'a, 'input>(
    dict: roxmltree::Node<'a, 'input>,
    key: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    let mut values = dict.children().filter(roxmltree::Node::is_element);
    while let (Some(name), Some(value)) = (values.next(), values.next()) {
        if name.has_tag_name("key") && name.text() == Some(key) {
            return Some(value);
        }
    }
    None
}

fn load_pls(text: &str) -> Result<Vec<String>, String> {
    let mut section = false;
    let mut found = false;
    let mut entries = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
    {
        if line.starts_with('[') {
            section = line.eq_ignore_ascii_case("[playlist]");
            found |= section;
        } else if section
            && let Some((key, value)) = line.split_once('=')
            && let Some(index) = key
                .trim()
                .to_ascii_lowercase()
                .strip_prefix("file")
                .and_then(|index| index.parse::<u32>().ok())
                .filter(|&index| index > 0)
            && !value.trim().is_empty()
        {
            entries.insert(index, value.trim().to_owned());
        }
    }
    if !found {
        return Err("Invalid PLS playlist: missing [playlist].".into());
    }
    Ok(entries.into_values().collect())
}

fn load_xspf(text: &str, path: &Path) -> Result<Vec<String>, String> {
    let options = roxmltree::ParsingOptions {
        nodes_limit: 100_000,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(text, options)
        .map_err(|error| format!("Invalid XSPF playlist: {error}"))?;
    let root = document.root_element();
    if root.tag_name().name() != "playlist"
        || root.tag_name().namespace().is_some_and(|ns| ns != XSPF)
    {
        return Err("Invalid XSPF playlist: expected a playlist element.".into());
    }
    let ns = root.tag_name().namespace();
    let named = |node: roxmltree::Node<'_, '_>, name| {
        node.is_element() && node.tag_name().namespace() == ns && node.tag_name().name() == name
    };
    let absolute = std::path::absolute(path).map_err(|error| error.to_string())?;
    let base =
        Url::from_file_path(absolute).map_err(|_| "Couldn’t resolve the playlist location.")?;
    let rebase = |base: &Url, node: roxmltree::Node<'_, '_>| -> Option<Url> {
        node.attribute((XML, "base"))
            .map_or_else(|| Some(base.clone()), |uri| base.join(uri).ok())
    };
    let base = rebase(&base, root).ok_or("Invalid XSPF base URL.")?;
    let mut files = Vec::new();
    for list in root.children().filter(|&node| named(node, "trackList")) {
        let Some(base) = rebase(&base, list) else {
            continue;
        };
        for track in list.children().filter(|&node| named(node, "track")) {
            let Some(base) = rebase(&base, track) else {
                continue;
            };
            let location = track
                .children()
                .filter(|&node| named(node, "location"))
                .find_map(|node| {
                    let text = node.text()?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    if stream_scheme(text).is_some()
                        || (cfg!(windows) && Path::new(text).is_absolute())
                    {
                        return normalize(text);
                    }
                    let url = rebase(&base, node)?.join(text).ok()?;
                    (crate::device_source::Source::parse(url.as_str()).is_none())
                        .then(|| normalize(url.as_str()))?
                });
            if let Some(location) = location {
                files.push(location);
            }
        }
    }
    Ok(files)
}

pub fn save(path: &Path, playlist: &Playlist) -> Result<PathBuf, String> {
    let actual = if path.extension().is_none() {
        path.with_extension("coffee.json")
    } else {
        path.to_owned()
    };
    let data = serde_json::to_vec_pretty(playlist).map_err(|e| e.to_string())?;
    fs::write(&actual, data).map_err(|e| e.to_string())?;
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_devices_are_not_imported_from_playlists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.m3u");
        fs::write(
            &path,
            "#EXTM3U\ncdda://\ndvd://menu\nhttps://example.org/clip.mp4\n",
        )
        .unwrap();
        assert_eq!(load(&path).unwrap().files, ["https://example.org/clip.mp4"]);
        assert_eq!(normalize("cdda://").as_deref(), Some("cdda://"));
    }

    #[test]
    fn normalizes_file_uris_and_rejects_non_media_protocols() {
        #[cfg(unix)]
        assert_eq!(
            normalize("file:///run/media/WD/one%20two.mp4").unwrap(),
            "/run/media/WD/one two.mp4"
        );
        #[cfg(windows)]
        assert_eq!(
            normalize("file:///C:/Media/one%20two.mp4").unwrap(),
            r"C:\Media\one two.mp4"
        );
        assert_eq!(
            normalize("https://example.org/media.m3u8").unwrap(),
            "https://example.org/media.m3u8"
        );
        assert!(normalize("javascript:alert(1)").is_none());
        assert!(normalize("https://").is_none());
    }

    #[test]
    fn accepts_rtsp_and_multicast_but_rejects_malformed_or_unrelated_urls() {
        assert_eq!(
            normalize_stream("RTSP://some-camera.local:554/live").as_deref(),
            Some("rtsp://some-camera.local:554/live")
        );
        assert_eq!(
            normalize_stream("rtsps://user:code@camera.local/live").as_deref(),
            Some("rtsps://user:code@camera.local/live")
        );
        assert_eq!(
            normalize("udp://@239.5.5.5:1234?localaddr=127.0.0.1").as_deref(),
            Some("udp://239.5.5.5:1234?localaddr=127.0.0.1")
        );
        assert_eq!(
            normalize("rtp://[ff15::1234]:5004").as_deref(),
            Some("rtp://[ff15::1234]:5004")
        );
        for url in [
            "rtmps://camera.local/live/stream",
            "srt://127.0.0.1:9000?mode=caller",
            "rist://127.0.0.1:9001",
            "ftp://media.local/videos/clip.mp4",
            "sftp://viewer@media.local/videos/clip.mp4",
            "mms://media.local/live",
            "mmsh://media.local/live",
            "mmst://media.local/live",
            "smb://media.local/shared/clip.mp4",
            "nfs://media.local/export/clip.mp4?version=4",
        ] {
            assert_eq!(normalize_stream(url).as_deref(), Some(url));
        }
        for invalid in [
            "rtsp://",
            "rtsp:///only-path",
            "udp://239.5.5.5",
            "rtp://127.0.0.1:0",
            "udp://user@239.5.5.5:1234",
            "rtp://239.5.5.5:1234/not-a-channel",
            "srt://127.0.0.1",
            "rist://127.0.0.1:0",
            "https://host.invalid/\nrest",
            "ftp://host.invalid/",
            "ftp://user:password@host.invalid/media",
            "sftp:///media",
            "mms://",
            "smb://viewer:secret@media.local/shared/clip.mp4",
            "nfs://media.local/export/clip.mp4?uid=0",
            "smb://media.local/shared/",
            "dvd://1",
        ] {
            assert!(normalize_stream(invalid).is_none(), "accepted {invalid}");
        }
    }

    #[test]
    fn imports_asx_wpl_and_smil_references_in_order() {
        let temp = tempfile::tempdir().unwrap();
        for (extension, xml) in [
            (
                "ASX",
                r#"<ASX><ENTRY><REF HREF="song.mid"/><REF HREF="mirror.mid"/></ENTRY><entry><ref href="https://example.org/a.flac"/></entry></ASX>"#,
            ),
            (
                "wpl",
                r#"<?wpl version="1.0"?><smil><head><meta name="ignored" content="x"/></head><body><seq><media src="song.mid"/><media src="https://example.org/a.flac"/></seq></body></smil>"#,
            ),
            (
                "smil",
                r#"<smil xmlns="http://www.w3.org/ns/SMIL"><body><seq><audio src="song.mid"/><video src="https://example.org/a.flac"/></seq></body></smil>"#,
            ),
        ] {
            let path = temp.path().join(format!("set.{extension}"));
            fs::write(&path, xml).unwrap();
            let list = load(&path).unwrap();
            assert_eq!(
                list.files,
                [
                    temp.path().join("song.mid").to_string_lossy().into_owned(),
                    "https://example.org/a.flac".into()
                ],
            );
            assert_eq!(list.current, 0);
        }
    }

    #[test]
    fn pls_import_is_case_insensitive_and_sorts_file_numbers() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mix.PLS");
        fs::write(&path, "\u{feff}[PlayList]\r\nFile20=rtsp://camera.local/feed\r\nTitle2=Track\r\nfIlE2=Track with spaces.mid\r\nFile8=udp://@239.2.3.4:1234\r\nNumberOfEntries=3\r\nVersion=2\r\n[Other]\r\nFile3=no.mp3").unwrap();
        let list = load(&path).unwrap();
        assert_eq!(
            list.files,
            [
                temp.path()
                    .join("Track with spaces.mid")
                    .to_string_lossy()
                    .into_owned(),
                "udp://239.2.3.4:1234".into(),
                "rtsp://camera.local/feed".into(),
            ]
        );
        assert_eq!(list.current, 0);
    }

    #[test]
    fn xspf_resolves_relative_uris_and_preserves_track_order() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mix.xspf");
        fs::write(&path, r#"<?xml version="1.0"?>
<playlist xmlns="http://xspf.org/ns/0/" version="1">
  <trackList xml:base="Music/">
    <track><location>Play%20me.mid</location></track>
    <track><location>gopher://blocked.local/file.mp3</location><location xml:base="https://sound.local/">mix.mp3?track=1&amp;other=2</location></track>
    <track><location>rtsp://camera.local/live</location></track>
    <track><title>No location</title></track>
  </trackList>
</playlist>"#).unwrap();
        let list = load(&path).unwrap();
        assert_eq!(
            list.files,
            [
                temp.path()
                    .join("Music")
                    .join("Play me.mid")
                    .to_string_lossy()
                    .into_owned(),
                "https://sound.local/mix.mp3?track=1&other=2".into(),
                "rtsp://camera.local/live".into(),
            ]
        );
    }

    #[test]
    fn xspf_does_not_process_document_types_or_entities() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("invalid.xspf");
        fs::write(&path, r#"<!DOCTYPE playlist [<!ENTITY x SYSTEM "file:///etc/hosts">]>
<playlist xmlns="http://xspf.org/ns/0/"><trackList><track><location>&x;</location></track></trackList></playlist>"#).unwrap();
        assert!(load(&path).is_err());
    }

    #[test]
    fn imports_winamp_quicktime_and_itunes_references() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("Clip A.mp4");
        let uri = Url::from_file_path(&local).unwrap();
        let apple = format!(
            r#"<?xml version="1.0"?>{}
<plist version="1.0"><dict>
  <key>Tracks</key><dict>
    <key>42</key><dict><key>Name</key><string>One</string><key>Location</key><string>{uri}</string></dict>
    <key>71</key><dict><key>Location</key><string>https://example.org/two.mp4</string></dict>
    <key>99</key><dict><key>Name</key><string>Missing location</string></dict>
  </dict>
</dict></plist>"#,
            PLIST_DTD[0]
        );
        for (name, source, count) in [
            (
                "old.b4s",
                format!(
                    r#"<WinampXML><playlist><entry Playstring="{uri}" />
               <entry Playstring="https://example.org/two.mp4" /></playlist></WinampXML>"#
                ),
                2,
            ),
            (
                "link.qtl",
                format!(r#"<embed src="{uri}" autoplay="true"/>"#),
                1,
            ),
            ("Library.xml", apple, 2),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, source).unwrap();
            let list = load(&path).unwrap();
            assert_eq!(list.files.len(), count);
            assert_eq!(Path::new(&list.files[0]), local);
            if count == 2 {
                assert_eq!(list.files[1], "https://example.org/two.mp4");
            }
        }
        let path = dir.path().join("Invalid.xml");
        fs::write(&path, r#"<!DOCTYPE plist [<!ENTITY blocked "file.mp4">]><plist><dict><key>Tracks</key><dict><key>1</key><dict><key>Location</key><string>&blocked;</string></dict></dict></dict></plist>"#).unwrap();
        assert!(load(&path).is_err());
    }
}
