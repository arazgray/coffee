use crate::{crop::Bounds, prepare};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Avc,
    Hevc,
}

impl Codec {
    fn get(name: &str) -> Option<Self> {
        match name {
            "h264" => Some(Self::Avc),
            "hevc" => Some(Self::Hevc),
            _ => None,
        }
    }

    fn filter(self) -> &'static str {
        match self {
            Self::Avc => "h264_metadata",
            Self::Hevc => "hevc_metadata",
        }
    }

    fn headers(self) -> &'static str {
        match self {
            Self::Avc => "filter_units=pass_types=7,trace_headers",
            Self::Hevc => "filter_units=pass_types=32-33,trace_headers",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    coded: (u32, u32),
    margins: [u32; 4], // left, right, top, bottom, in luma samples
    unit: (u32, u32),
}

impl Header {
    fn parse(codec: Codec, fields: &HashMap<String, u32>) -> Option<Self> {
        let get = |name: &str| fields.get(name).copied();
        let chroma = if get("separate_colour_plane_flag") == Some(1) {
            0
        } else {
            get("chroma_format_idc").or((codec == Codec::Avc).then_some(1))?
        };
        let (sx, sy) = match chroma {
            0 | 3 => (1, 1),
            1 => (2, 2),
            2 => (2, 1),
            _ => return None,
        };
        let (coded, unit, prefix, cropped) = match codec {
            Codec::Avc => {
                let frame = 2_u32.checked_sub(get("frame_mbs_only_flag")?)?;
                let coded = (
                    get("pic_width_in_mbs_minus1")?
                        .checked_add(1)?
                        .checked_mul(16)?,
                    get("pic_height_in_map_units_minus1")?
                        .checked_add(1)?
                        .checked_mul(16 * frame)?,
                );
                (
                    coded,
                    (sx, sy * frame),
                    "frame_crop",
                    get("frame_cropping_flag")?,
                )
            }
            Codec::Hevc => (
                (
                    get("pic_width_in_luma_samples")?,
                    get("pic_height_in_luma_samples")?,
                ),
                (sx, sy),
                "conf_win",
                get("conformance_window_flag")?,
            ),
        };
        let mut margins = [0; 4];
        if cropped != 0 {
            for (i, side) in ["left", "right", "top", "bottom"].into_iter().enumerate() {
                margins[i] = get(&format!("{prefix}_{side}_offset"))?.checked_mul(if i < 2 {
                    unit.0
                } else {
                    unit.1
                })?;
            }
        }
        let header = Self {
            coded,
            margins,
            unit,
        };
        header.size()?;
        Some(header)
    }

    fn size(self) -> Option<(u32, u32)> {
        let (w, h) = self.coded;
        let [l, r, t, b] = self.margins;
        let (w, h) = (
            w.checked_sub(l)?.checked_sub(r)?,
            h.checked_sub(t)?.checked_sub(b)?,
        );
        (w > 0 && h > 0 && w <= 16880 && h <= 16880).then_some((w, h))
    }
}

fn container(path: &Path) -> Option<(&'static str, &'static str)> {
    let extension = path.extension()?.to_str()?;
    ["mp4", "mov", "mkv"]
        .into_iter()
        .find(|ext| extension.eq_ignore_ascii_case(ext))
        .map(|ext| (ext, if ext == "mkv" { "matroska" } else { ext }))
}

pub fn available(path: &str, codec: &str) -> bool {
    Codec::get(codec).is_some()
        && Path::new(path).is_absolute()
        && container(Path::new(path)).is_some()
}

fn process_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "Video cropping needs FFmpeg and ffprobe.".into()
    } else {
        format!("Couldn’t run the video crop tools: {e}")
    }
}

fn probe(path: &Path) -> Result<Value, String> {
    let out = prepare::ffprobe()
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .map_err(process_error)?;
    if !out.status.success() {
        return Err("Couldn’t read the video file with ffprobe.".into());
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|_| "Couldn’t read the video’s stream properties.".into())
}

fn read_headers(path: &Path, index: u64, codec: Codec, all: bool) -> Result<Header, String> {
    let mut command = prepare::ffmpeg();
    command
        .args([
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-v",
            "info",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            &format!("0:{index}"),
            "-c",
            "copy",
            "-bsf:v",
            if all {
                codec.headers()
            } else {
                "trace_headers"
            },
        ]);
    if !all {
        command.args(["-frames:v", "1"]);
    }
    let mut child = command
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(process_error)?;
    let mut header = None;
    let mut fields: Option<HashMap<String, u32>> = None;
    let mut error = String::new();
    let mut record = |fields: Option<HashMap<String, u32>>| -> Result<(), String> {
        if let Some(fields) = fields {
            let next =
                Header::parse(codec, &fields).ok_or("Couldn’t read the video’s crop headers.")?;
            if header.is_some_and(|previous| previous != next) {
                return Err("Can’t crop this video without re-encoding: its frame layout changes during playback.".into());
            }
            header = Some(next);
        }
        Ok(())
    };
    let parse = (|| {
        for line in BufReader::new(child.stderr.take().unwrap()).lines() {
            let line = line.map_err(process_error)?;
            if line.starts_with("[trace_headers ")
                && let Some((_, detail)) = line.split_once("] ")
            {
                if let Some((entry, value)) = detail.rsplit_once(" = ") {
                    if let (Some(fields), Some(key), Ok(value)) = (
                        fields.as_mut(),
                        entry.split_whitespace().nth(1),
                        value.trim().parse::<u32>(),
                    ) {
                        fields.insert(key.to_owned(), value);
                    }
                } else {
                    record(fields.take())?;
                    if detail.trim() == "Sequence Parameter Set" {
                        fields = Some(HashMap::new());
                    }
                }
            } else if !line.is_empty() {
                error = line;
            }
        }
        record(fields)
    })();
    if parse.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(process_error)?;
    parse?;
    if !status.success() {
        eprintln!("Coffee video crop headers: {error}");
        return Err("Couldn’t check the video’s crop headers with FFmpeg.".into());
    }
    header.ok_or_else(|| "No H.264/H.265 crop headers were found.".into())
}

fn streams(meta: &Value) -> Result<&[Value], String> {
    meta["streams"]
        .as_array()
        .map(Vec::as_slice)
        .filter(|tracks| !tracks.is_empty())
        .ok_or_else(|| "The file has no readable streams.".into())
}

fn moving_video(meta: &Value) -> Result<&Value, String> {
    let mut videos = streams(meta)?.iter().filter(|track| {
        track["codec_type"] == "video" && track["disposition"]["attached_pic"].as_i64() != Some(1)
    });
    let video = videos.next().ok_or("There is no video track to crop.")?;
    if videos.next().is_some() {
        return Err("Only files with one video track can be cropped without re-encoding.".into());
    }
    Ok(video)
}

fn rotation(video: &Value) -> Result<i32, String> {
    let Some(matrix) = video["side_data_list"].as_array().and_then(|items| {
        items
            .iter()
            .find(|item| item["side_data_type"] == "Display Matrix")
    }) else {
        return Ok(0);
    };
    let raw = matrix["displaymatrix"]
        .as_str()
        .ok_or("Unsupported video orientation.")?;
    let values: Vec<i64> = raw
        .lines()
        .filter_map(|line| line.split_once(':'))
        .flat_map(|(_, values)| values.split_whitespace())
        .filter_map(|n| n.parse().ok())
        .collect();
    // Ignore translation, but reject reflection, non-right angles, or scaling.
    let valid = values.len() == 9
        && match (values[0], values[1], values[3], values[4]) {
            (65536, 0, 0, 65536)
            | (-65536, 0, 0, -65536)
            | (0, 65536, -65536, 0)
            | (0, -65536, 65536, 0) => true,
            _ => false,
        };
    if !valid || values[2] != 0 || values[5] != 0 || values[8] != 1 << 30 {
        return Err(
            "This video uses an orientation that Coffee can’t crop without re-encoding.".into(),
        );
    }
    let angle = matrix["rotation"]
        .as_i64()
        .ok_or("Unsupported video orientation.")?;
    Ok((-angle).rem_euclid(360) as i32)
}

pub struct Plan {
    path: PathBuf,
    extension: &'static str,
    muxer: &'static str,
    codec: Codec,
    index: u64,
    meta: Value,
    header: Header,
    rotation: i32,
    modified: Option<SystemTime>,
    bytes: u64,
}

impl Plan {
    pub fn inspect(path: PathBuf) -> Result<Self, String> {
        let (extension, muxer) =
            container(&path).ok_or("Video cropping supports MP4, MOV, and MKV files.")?;
        let file = fs::metadata(&path).map_err(|e| format!("Couldn’t open the video: {e}"))?;
        if !file.is_file() {
            return Err("Video cropping needs a local file.".into());
        }
        let meta = probe(&path)?;
        let format = meta["format"]["format_name"].as_str().unwrap_or_default();
        let brand = meta["format"]["tags"]["major_brand"].as_str();
        if (muxer == "matroska" && !format.contains("matroska"))
            || (muxer != "matroska"
                && (!format.contains("mov")
                    || brand.is_some_and(|brand| (brand == "qt  ") != (muxer == "mov"))))
        {
            return Err("The file’s container doesn’t match its extension.".into());
        }
        let video = moving_video(&meta)?;
        let codec = video["codec_name"]
            .as_str()
            .and_then(Codec::get)
            .ok_or("Only H.264 and H.265 can be cropped without re-encoding.")?;
        if video["sample_aspect_ratio"]
            .as_str()
            .is_some_and(|sar| !matches!(sar, "1:1" | "N/A"))
        {
            return Err("Video cropping currently needs square pixels.".into());
        }
        let index = video["index"]
            .as_u64()
            .ok_or("Couldn’t find the video track.")?;
        let rotation = rotation(video)?;
        let header = read_headers(&path, index, codec, false)?;
        let size = header.size().unwrap();
        if (Some(u64::from(size.0)), Some(u64::from(size.1)))
            != (video["width"].as_u64(), video["height"].as_u64())
        {
            return Err("The container and video headers disagree about the frame size.".into());
        }
        Ok(Self {
            path,
            extension,
            muxer,
            codec,
            index,
            meta,
            header,
            rotation,
            modified: file.modified().ok(),
            bytes: file.len(),
        })
    }

    pub fn display_size(&self) -> (u32, u32) {
        self.orient(self.header.size().unwrap())
    }

    pub fn grid(&self) -> (u32, u32) {
        self.orient(self.header.unit)
    }

    pub fn rotation(&self) -> i32 {
        self.rotation
    }

    fn orient(&self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.rotation % 180 == 0 {
            (w, h)
        } else {
            (h, w)
        }
    }

    pub fn suggested_name(&self) -> String {
        let name = self.path.file_stem().unwrap_or_default().to_string_lossy();
        format!("{name}-cropped.{}", self.extension)
    }

    fn unchanged(&self) -> bool {
        fs::metadata(&self.path)
            .is_ok_and(|file| file.len() == self.bytes && file.modified().ok() == self.modified)
    }

    pub fn reusable_for(&self, path: &Path) -> bool {
        self.path == path && self.modified.is_some() && self.unchanged()
    }

    fn change(&self, (x, y, w, h): Bounds) -> Result<(Header, (u32, u32)), String> {
        let frame = self.header.size().unwrap();
        let (iw, ih) = (frame.0 as i32, frame.1 as i32);
        let (vw, vh) = self.display_size();
        if x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > vw as i32 || y + h > vh as i32 {
            return Err("Choose an area inside the video.".into());
        }
        let (x, y, w, h) = match self.rotation {
            0 => (x, y, w, h),
            90 => (y, ih - x - w, h, w),
            180 => (iw - x - w, ih - y - h, w, h),
            270 => (iw - y - h, x, h, w),
            _ => return Err("Unsupported video orientation.".into()),
        };
        let mut header = self.header;
        for (i, (margin, delta)) in header
            .margins
            .iter_mut()
            .zip([x, iw - x - w, y, ih - y - h])
            .enumerate()
        {
            *margin += delta as u32;
            if !margin.is_multiple_of(if i < 2 {
                self.header.unit.0
            } else {
                self.header.unit.1
            }) {
                return Err("The selected crop doesn’t align with this video’s codec grid.".into());
            }
        }
        if header == self.header {
            return Err("Choose a smaller area to crop.".into());
        }
        Ok((header, (w as u32, h as u32)))
    }

    pub fn export(&self, dest: &Path, bounds: Bounds) -> Result<PathBuf, String> {
        let (header, size) = self.change(bounds)?;
        if !self.unchanged()
            || read_headers(&self.path, self.index, self.codec, true)? != self.header
        {
            return Err("The source video changed. Reopen it before cropping.".into());
        }
        let output = if dest.extension().is_none() {
            dest.with_extension(self.extension)
        } else {
            dest.to_owned()
        };
        if !output
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(self.extension))
        {
            return Err(format!(
                "Save the crop as .{} to keep the original container.",
                self.extension
            ));
        }
        if output.exists() {
            return Err("That file already exists. Choose a different name.".into());
        }
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("Couldn’t create the cropped copy: {e}"))?;
        // FFmpeg can’t open a NamedTempFile while its handle is open on Windows.
        let staging = temporary.into_temp_path();
        let [l, r, t, b] = header.margins;
        let filter = format!(
            "{}=crop_left={l}:crop_right={r}:crop_top={t}:crop_bottom={b}",
            self.codec.filter()
        );
        let mut command = prepare::ffmpeg();
        command
            .args([
                "-hide_banner",
                "-nostdin",
                "-y",
                "-v",
                "error",
                "-xerror",
                "-protocol_whitelist",
                "file",
                "-i",
            ])
            .arg(&self.path)
            .args([
                "-map",
                "0",
                "-copy_unknown",
                "-map_metadata",
                "0",
                "-map_chapters",
                "0",
                "-copyts",
                "-avoid_negative_ts",
                "disabled",
                "-c",
                "copy",
                &format!("-bsf:{}", self.index),
                &filter,
            ]);
        for (index, stream) in streams(&self.meta)?.iter().enumerate() {
            if self.muxer != "matroska"
                && let Some(tag) = stream["codec_tag_string"].as_str().filter(|tag| {
                    tag.len() == 4 && tag.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
                })
            {
                command.args([format!("-tag:{index}"), tag.to_owned()]);
            }
            if let Some(flags) = stream["disposition"].as_object() {
                let flags = flags
                    .iter()
                    .filter(|(_, set)| set.as_u64() == Some(1))
                    .map(|(flag, _)| flag.as_str())
                    .collect::<Vec<_>>()
                    .join("+");
                command
                    .arg(format!("-disposition:{index}"))
                    .arg(if flags.is_empty() {
                        "0"
                    } else {
                        flags.as_str()
                    });
            }
        }
        if self.muxer != "matroska"
            && let Some(brand) = self.meta["format"]["tags"]["major_brand"]
                .as_str()
                .filter(|tag| tag.len() == 4)
        {
            command.args(["-brand", brand]);
        }
        let result = command
            .args(["-f", self.muxer])
            .arg(staging.as_os_str())
            .output()
            .map_err(process_error)?;
        if !result.status.success() {
            let log = String::from_utf8_lossy(&result.stderr);
            eprintln!("Coffee video crop: {log}");
            return Err("FFmpeg couldn’t crop this file while keeping all its streams.".into());
        }
        let exported = probe(&staging)?;
        let video = moving_video(&exported)?;
        let copied = streams(&self.meta)?
            .iter()
            .zip(streams(&exported)?)
            .all(|(a, b)| {
                a["codec_name"] == b["codec_name"]
                    && a["codec_type"] == b["codec_type"]
                    && a["disposition"] == b["disposition"]
                    && a["codec_tag_string"] == b["codec_tag_string"]
                    && ["language", "title"]
                        .iter()
                        .all(|tag| a["tags"][*tag] == b["tags"][*tag])
            });
        if !self.unchanged()
            || !copied
            || streams(&self.meta)?.len() != streams(&exported)?.len()
            || (video["width"].as_u64(), video["height"].as_u64())
                != (Some(u64::from(size.0)), Some(u64::from(size.1)))
            || rotation(video)? != self.rotation
            || [
                "sample_aspect_ratio",
                "color_range",
                "color_space",
                "color_transfer",
                "color_primaries",
                "pix_fmt",
            ]
            .iter()
            .any(|field| video[*field] != moving_video(&self.meta).unwrap()[*field])
        {
            return Err("The cropped copy couldn’t be verified. No output was saved.".into());
        }
        staging.persist_noclobber(&output).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                "That file already exists. Choose a different name.".into()
            } else {
                format!("Couldn’t save the cropped copy: {e}")
            }
        })?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avc_header_includes_padding_and_interlaced_crop_units() {
        let fields = [
            ("pic_width_in_mbs_minus1", 19),
            ("pic_height_in_map_units_minus1", 5),
            ("frame_mbs_only_flag", 0),
            ("frame_cropping_flag", 1),
            ("frame_crop_left_offset", 1),
            ("frame_crop_right_offset", 0),
            ("frame_crop_top_offset", 0),
            ("frame_crop_bottom_offset", 3),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        let header = Header::parse(Codec::Avc, &fields).unwrap();
        assert_eq!(header.coded, (320, 192));
        assert_eq!(header.size(), Some((318, 180)));
        assert_eq!(header.unit, (2, 4));
    }

    #[test]
    fn portrait_crops_map_back_to_encoded_axes_without_revealing_padding() {
        let plan = Plan {
            path: PathBuf::from("portrait.mov"),
            extension: "mov",
            muxer: "mov",
            codec: Codec::Hevc,
            index: 0,
            meta: Value::Null,
            header: Header {
                coded: (320, 192),
                margins: [0, 2, 0, 14],
                unit: (2, 2),
            },
            rotation: 90,
            modified: None,
            bytes: 0,
        };
        assert_eq!(plan.display_size(), (178, 318));
        let (header, size) = plan.change((14, 24, 100, 200)).unwrap();
        assert_eq!(size, (200, 100));
        assert_eq!(header.margins, [24, 96, 64, 28]);
        assert!(plan.change((13, 24, 100, 200)).is_err());
    }
}
