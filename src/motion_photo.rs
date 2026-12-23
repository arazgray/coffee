//! Bounded reads of the clip embedded in a local Android Motion Photo.
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    time::SystemTime,
};

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const CAMERA: &str = "http://ns.google.com/photos/1.0/camera/";
const CONTAINER: &str = "http://ns.google.com/photos/1.0/container/";
const ITEM: &str = "http://ns.google.com/photos/1.0/container/item/";
const MAX_VIDEO: u64 = 512 * 1024 * 1024;
const MAX_JPEG_HEADER: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct Clip {
    path: PathBuf,
    range: Range<u64>,
    stamp: (u64, Option<SystemTime>),
}

impl Clip {
    pub fn find(path: &Path) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let jpeg = matches!(ext.as_str(), "jpg" | "jpeg" | "jpe" | "jfif");
        if !jpeg && !matches!(ext.as_str(), "heic" | "heif" | "avif") {
            return None;
        }
        let (file, stamp) = open_file(path)?;
        let mut reader = BufReader::new(file);
        let size = stamp.0;
        let range = if jpeg {
            let (xmp, samsung) = jpeg_metadata(&mut reader, size)?;
            xmp.and_then(|clip| checked_movie(&mut reader, clip, size))
                .or_else(|| {
                    if !samsung {
                        return None;
                    }
                    let clip = samsung_clip(&mut reader, size)?;
                    checked_movie(&mut reader, clip, size)
                })?
        } else {
            let clip = bmff_motion(&mut reader, size)?;
            checked_movie(&mut reader, clip, size)?
        };
        Some(Self {
            path: path.to_owned(),
            range,
            stamp,
        })
    }

    pub fn photo(&self) -> &Path {
        &self.path
    }

    pub fn open(&self) -> Option<(File, Range<u64>)> {
        let (mut file, stamp) = open_file(&self.path)?;
        if stamp != self.stamp {
            return None;
        }
        file.seek(SeekFrom::Start(self.range.start)).ok()?;
        Some((file, self.range.clone()))
    }
}

fn open_file(path: &Path) -> Option<(File, (u64, Option<SystemTime>))> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file()
        .then(|| (file, (meta.len(), meta.modified().ok())))
}

fn jpeg_metadata(reader: &mut BufReader<File>, size: u64) -> Option<(Option<Range<u64>>, bool)> {
    let mut pair = [0; 2];
    reader.read_exact(&mut pair).ok()?;
    if pair != [0xff, 0xd8] {
        return None;
    }
    let mut samsung = false;
    let mut position = 2;
    for _ in 0..192 {
        if position > MAX_JPEG_HEADER {
            break;
        }
        reader.read_exact(&mut pair).ok()?;
        if pair[0] != 0xff || matches!(pair[1], 0xda | 0xd9) {
            break;
        }
        if pair[1] == 0xff {
            reader.seek_relative(-1).ok()?;
            position += 1;
            continue;
        }
        let marker = pair[1];
        reader.read_exact(&mut pair).ok()?;
        let length = usize::from(u16::from_be_bytes(pair)).checked_sub(2)?;
        position += 4 + length as u64;
        if marker != 0xe1 {
            reader.seek_relative(length as i64).ok()?;
            continue;
        }
        let mut segment = vec![0; length];
        reader.read_exact(&mut segment).ok()?;
        if let Some(xml) = segment.strip_prefix(XMP) {
            if let Some((clip, flagged)) = xmp_clip(xml, size) {
                samsung |= flagged;
                if clip.is_some() {
                    return Some((clip, samsung));
                }
            }
        } else if segment.starts_with(b"Exif\0\0")
            && segment
                .windows(7)
                .any(|s| s.eq_ignore_ascii_case(b"samsung"))
        {
            // Legacy Galaxy files have no Google directory. Avoid seeking to
            // the tail of every ordinary JPEG on a slow external disk.
            samsung = true;
        }
    }
    Some((None, samsung))
}

fn xmp_clip(xml: &[u8], size: u64) -> Option<(Option<Range<u64>>, bool)> {
    let xml = std::str::from_utf8(xml).ok()?.trim_end_matches('\0');
    let document = roxmltree::Document::parse(xml).ok()?;
    let motion = document.descendants().any(|n| {
        ["MotionPhoto", "MicroVideo"]
            .iter()
            .any(|key| n.attribute((CAMERA, *key)) == Some("1"))
    });
    let by_directory = || {
        let directory = document
            .descendants()
            .find(|n| n.has_tag_name((CONTAINER, "Directory")))?;
        let items: Vec<_> = directory
            .descendants()
            .filter(|n| n.attribute((ITEM, "Mime")).is_some())
            .take(33)
            .collect();
        let first = items.first()?;
        if items.len() > 32 || first.attribute((ITEM, "Semantic")) != Some("Primary") {
            return None;
        }
        let mut end = size;
        let mut clip = None;
        for item in items[1..].iter().rev() {
            let length = item.attribute((ITEM, "Length"))?.parse::<u64>().ok()?;
            let start = end.checked_sub(length)?;
            if length > 0
                && item.attribute((ITEM, "Semantic")) == Some("MotionPhoto")
                && matches!(
                    item.attribute((ITEM, "Mime")),
                    Some("video/mp4" | "video/quicktime")
                )
            {
                clip = Some(start..end);
            }
            end = start;
        }
        clip
    };
    let legacy = || {
        if !motion {
            return None;
        }
        let length = document
            .descendants()
            .find_map(|n| n.attribute((CAMERA, "MicroVideoOffset")))?
            .parse::<u64>()
            .ok()?;
        Some(size.checked_sub(length)?..size)
    };
    Some((by_directory().or_else(legacy), motion))
}

fn samsung_clip(reader: &mut (impl Read + Seek), end: u64) -> Option<Range<u64>> {
    reader.seek(SeekFrom::Start(end.checked_sub(8)?)).ok()?;
    let mut footer = [0; 8];
    reader.read_exact(&mut footer).ok()?;
    if &footer[4..] != b"SEFT" {
        return None;
    }
    let length = usize::try_from(u32::from_le_bytes(footer[..4].try_into().ok()?)).ok()?;
    if !(12..=65_536).contains(&length) {
        return None;
    }
    let directory = end.checked_sub(length as u64 + 8)?;
    reader.seek(SeekFrom::Start(directory)).ok()?;
    let mut data = vec![0; length];
    reader.read_exact(&mut data).ok()?;
    let u32le = |bytes: &[u8]| Some(u64::from(u32::from_le_bytes(bytes.try_into().ok()?)));
    if &data[..4] != b"SEFH" {
        return None;
    }
    let entries = usize::try_from(u32le(&data[8..12])?).ok()?;
    for item in data
        .get(12..12usize.checked_add(entries.checked_mul(12)?)?)?
        .chunks_exact(12)
    {
        if item[..4] != [0, 0, 0x30, 0x0a] {
            continue;
        }
        let start = directory.checked_sub(u32le(&item[4..8])?)?;
        let length = u32le(&item[8..12])?;
        let end = start.checked_add(length)?;
        if length < 24 || end > directory {
            return None;
        }
        reader.seek(SeekFrom::Start(start)).ok()?;
        let mut header = [0; 8];
        reader.read_exact(&mut header).ok()?;
        let name = b"MotionPhoto_Data";
        if u32le(&header[4..])? != name.len() as u64 {
            return None;
        }
        let mut actual = [0; 16];
        reader.read_exact(&mut actual).ok()?;
        if &actual != name {
            return None;
        }
        let payload = start.checked_add(24)?;
        if end - payload == 12 {
            let mut reference = [0; 12];
            reader.read_exact(&mut reference).ok()?;
            if &reference[..4] == b"mpv2" {
                let offset = u64::from(u32::from_be_bytes(reference[4..8].try_into().ok()?));
                let size = u64::from(u32::from_be_bytes(reference[8..].try_into().ok()?));
                return Some(offset..offset.checked_add(size)?);
            }
        }
        return Some(payload..end);
    }
    None
}

struct Header {
    kind: [u8; 4],
    body: Range<u64>,
}

fn box_at(reader: &mut (impl Read + Seek), at: u64, end: u64) -> Option<Header> {
    if end.checked_sub(at)? < 8 {
        return None;
    }
    reader.seek(SeekFrom::Start(at)).ok()?;
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes).ok()?;
    let kind = bytes[4..].try_into().ok()?;
    let raw = u32::from_be_bytes(bytes[..4].try_into().ok()?);
    let (size, header) = match raw {
        0 => (end - at, 8),
        1 => {
            reader.read_exact(&mut bytes).ok()?;
            (u64::from_be_bytes(bytes), 16)
        }
        n => (u64::from(n), 8),
    };
    let next = at.checked_add(size)?;
    (size >= header && next <= end).then(|| Header {
        kind,
        body: at + header..next,
    })
}

fn bmff_motion(reader: &mut (impl Read + Seek), size: u64) -> Option<Range<u64>> {
    let first = box_at(reader, 0, size)?;
    if &first.kind != b"ftyp" {
        return None;
    }
    let mut at = first.body.end;
    for _ in 0..128 {
        let atom = box_at(reader, at, size)?;
        if &atom.kind == b"mpvd" {
            return Some(atom.body);
        }
        if &atom.kind == b"sefd" {
            return samsung_clip(reader, atom.body.end);
        }
        at = atom.body.end;
    }
    None
}

fn checked_movie(
    reader: &mut (impl Read + Seek),
    clip: Range<u64>,
    file: u64,
) -> Option<Range<u64>> {
    if clip.start < 16
        || clip.end > file
        || !(24..=MAX_VIDEO).contains(&clip.end.checked_sub(clip.start)?)
    {
        return None;
    }
    let ftyp = box_at(reader, clip.start, clip.end)?;
    if &ftyp.kind != b"ftyp" || ftyp.body.end - ftyp.body.start < 8 {
        return None;
    }
    let mut at = ftyp.body.end;
    let (mut media, mut index) = (false, false);
    for _ in 0..256 {
        let next = box_at(reader, at, clip.end)?;
        media |= &next.kind == b"mdat" && !next.body.is_empty();
        index |= &next.kind == b"moov" && !next.body.is_empty();
        if media && index {
            return Some(clip);
        }
        at = next.body.end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        let mut out = ((bytes.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(tag);
        out.extend_from_slice(bytes);
        out
    }

    fn film() -> Vec<u8> {
        [
            atom(b"ftyp", b"isom\0\0\0\0"),
            atom(b"mdat", b"pixels"),
            atom(b"moov", b"index"),
        ]
        .concat()
    }

    fn jpeg(xmp: &str, data: &[u8]) -> Vec<u8> {
        let mut photo = vec![0xff, 0xd8, 0xff, 0xe1];
        photo.extend(((XMP.len() + xmp.len() + 2) as u16).to_be_bytes());
        photo.extend(XMP);
        photo.extend(xmp.as_bytes());
        photo.extend_from_slice(b"\xff\xd9");
        photo.extend(data);
        photo
    }

    #[test]
    fn parses_pixel_item_directory_and_excludes_other_appended_items() {
        let movie = film();
        let metadata = format!(
            r#"
          <rdf xmlns:c="{CONTAINER}" xmlns:i="{ITEM}">
            <c:Directory>
              <c:Item i:Mime="image/jpeg" i:Semantic="Primary"/>
              <c:Item i:Mime="video/mp4" i:Semantic="MotionPhoto" i:Length="{}"/>
              <c:Item i:Mime="image/jpeg" i:Semantic="GainMap" i:Length="4"/>
            </c:Directory>
          </rdf>"#,
            movie.len()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo.jpg");
        let bytes = jpeg(&metadata, &[movie.as_slice(), b"tail"].concat());
        std::fs::write(&file, &bytes).unwrap();
        let clip = Clip::find(&file).unwrap();
        let (handle, range) = clip.open().unwrap();
        assert_eq!(range.end, bytes.len() as u64 - 4);
        let mut isolated = Vec::new();
        handle
            .take(range.end - range.start)
            .read_to_end(&mut isolated)
            .unwrap();
        assert_eq!(isolated, movie);
        std::fs::write(&file, b"changed").unwrap();
        assert!(clip.open().is_none());
    }

    #[test]
    fn supports_legacy_camera_offsets_but_rejects_truncated_video() {
        let movie = film();
        let metadata = format!(
            r#"<x xmlns:g="{CAMERA}" g:MicroVideo="1" g:MicroVideoOffset="{}"/>"#,
            movie.len()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old.jpg");
        std::fs::write(&file, jpeg(&metadata, &movie)).unwrap();
        assert!(Clip::find(&file).is_some());
        std::fs::write(&file, jpeg(&metadata, &movie[..movie.len() - 3])).unwrap();
        assert!(Clip::find(&file).is_none());
    }

    #[test]
    fn finds_mpvd_payload_without_reading_the_primary_image() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("motion.heic");
        let movie = film();
        let bytes = [
            atom(b"ftyp", b"heic\0\0\0\0"),
            atom(b"mdat", b"the still image"),
            atom(b"mpvd", &movie),
        ]
        .concat();
        std::fs::write(&file, &bytes).unwrap();
        let clip = Clip::find(&file).unwrap();
        assert_eq!(
            clip.range,
            (bytes.len() - movie.len()) as u64..bytes.len() as u64
        );
    }
}
