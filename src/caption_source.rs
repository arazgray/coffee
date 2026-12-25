//! Read local caption formats that libmpv does not read as sidecars.
//! The resulting WebVTT carries cue timing and text, not layout or styling.
use std::{
    io::{BufWriter, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct Cue {
    start: u64,
    end: u64,
    text: String,
}

fn cue(cues: &mut Vec<Cue>, (start, end): (u64, u64), text: String) {
    if start < end && !text.trim().is_empty() {
        cues.push(Cue { start, end, text });
    }
}

pub fn prepare(path: &Path) -> Result<Option<NamedTempFile>, String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "ttml" | "dfxp" | "usf" | "stl") {
        return Ok(None);
    }
    let bytes = crate::library::read_bounded(path, LIMIT)
        .map_err(|error| format!("Couldn’t read the subtitle file: {error}"))?;
    let mut cues = if extension == "stl" {
        if !matches!(bytes.get(3..11), Some(b"STL25.01" | b"STL30.01")) {
            // Spruce STL shares the extension and uses the normal decoder.
            return Ok(None);
        }
        ebu_stl(&bytes)?
    } else {
        xml_captions(&xml_text(&bytes)?, &extension)?
    };
    if cues.is_empty() {
        return Err("The subtitle file has no usable timed captions.".into());
    }
    cues.sort_by_key(|cue| cue.start);
    let mut file = tempfile::Builder::new()
        .prefix("coffee-captions-")
        .suffix(".vtt")
        .tempfile()
        .map_err(|error| error.to_string())?;
    write_vtt(&mut BufWriter::new(file.as_file_mut()), &cues)
        .map_err(|error| format!("Couldn’t prepare the subtitle file: {error}"))?;
    Ok(Some(file))
}

fn xml_text(bytes: &[u8]) -> Result<String, String> {
    let invalid = || "Expected UTF-8 or UTF-16 subtitle XML.".to_string();
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little = bytes[0] == 0xff;
        let (chunks, remainder) = bytes[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(invalid());
        }
        let units: Vec<_> = chunks
            .iter()
            .map(|&word| {
                if little {
                    u16::from_le_bytes(word)
                } else {
                    u16::from_be_bytes(word)
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|_| invalid())
    } else {
        std::str::from_utf8(bytes)
            .map(|text| text.trim_start_matches('\u{feff}').to_owned())
            .map_err(|_| invalid())
    }
}

use roxmltree::{Document, Node};

fn attribute<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == key)
        .map(|attribute| attribute.value())
}

#[derive(Clone, Copy)]
struct Clock {
    frames: f64,
    ticks: f64,
}

impl Clock {
    fn new(node: Node<'_, '_>) -> Self {
        let positive = |name| {
            attribute(node, name)
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|n| *n > 0.0 && n.is_finite())
        };
        let multiplier = attribute(node, "frameRateMultiplier")
            .and_then(|r| {
                let mut words = r.split_ascii_whitespace();
                let n: u32 = words.next()?.parse().ok()?;
                let d: u32 = words.next()?.parse().ok()?;
                (n > 0 && d > 0 && words.next().is_none()).then(|| f64::from(n) / f64::from(d))
            })
            .unwrap_or(1.0);
        let frames = positive("frameRate").unwrap_or(30.0) * multiplier;
        let ticks = positive("tickRate").unwrap_or_else(|| {
            if attribute(node, "timeBase") == Some("smpte") || positive("frameRate").is_some() {
                frames * positive("subFrameRate").unwrap_or(1.0)
            } else {
                1.0
            }
        });
        Self { frames, ticks }
    }

    fn time(self, value: &str) -> Option<u64> {
        let value = value.trim();
        let seconds = if value.contains(':') {
            let mut segments = value.split(':');
            let hours: u32 = segments.next()?.parse().ok()?;
            let minutes: u32 = segments.next()?.parse().ok()?;
            let seconds: f64 = segments.next()?.parse().ok()?;
            let frames = match segments.next() {
                Some(frame) => frame.parse::<f64>().ok()? / self.frames,
                None => 0.0,
            };
            if minutes >= 60
                || !(0.0..60.0).contains(&seconds)
                || !(0.0..1.0).contains(&frames)
                || segments.next().is_some()
            {
                return None;
            }
            f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds + frames
        } else {
            const UNITS: [(&str, f64); 4] = [("ms", 0.001), ("h", 3600.0), ("m", 60.0), ("s", 1.0)];
            let (number, unit) = UNITS
                .into_iter()
                .chain([("f", 1.0 / self.frames), ("t", 1.0 / self.ticks)])
                .find_map(|(suffix, unit)| Some((value.strip_suffix(suffix)?, unit)))?;
            number.parse::<f64>().ok()? * unit
        };
        (0.0..=864_000.0)
            .contains(&seconds)
            .then(|| (seconds * 1000.0).round() as u64)
    }
}

fn xml_captions(text: &str, format: &str) -> Result<Vec<Cue>, String> {
    const USF_DTD: &str = r#"<!DOCTYPE USFSubtitles SYSTEM "USFSubtitles.dtd">"#;
    let cleaned;
    let text = if format == "usf"
        && let Some(index) = text.find(USF_DTD)
    {
        cleaned = [&text[..index], &text[index + USF_DTD.len()..]].concat();
        &cleaned
    } else {
        text
    };
    let options = roxmltree::ParsingOptions {
        nodes_limit: 120_000,
        ..Default::default()
    };
    let document = Document::parse_with_options(text, options)
        .map_err(|error| format!("Invalid subtitle XML: {error}"))?;
    let root = document.root_element();
    let clock = Clock::new(root);
    let mut cues = Vec::new();
    if format == "usf" && root.has_tag_name("USFSubtitles") {
        for subtitle in root
            .children()
            .filter(|node| node.has_tag_name("subtitles"))
            .flat_map(|node| node.children())
            .filter(|node| node.has_tag_name("subtitle"))
        {
            if let (Some(start), Some(end)) = (
                attribute(subtitle, "start").and_then(|value| clock.time(value)),
                attribute(subtitle, "stop").and_then(|value| clock.time(value)),
            ) {
                let text = subtitle
                    .children()
                    .filter(|node| node.has_tag_name("text"))
                    .map(caption_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                cue(&mut cues, (start, end), text);
            }
        }
    } else if format != "usf" && root.tag_name().name() == "tt" {
        for body in root.children().filter(|node| node.has_tag_name("body")) {
            collect_ttml(body, 0, u64::MAX, clock, 0, &mut cues);
        }
    } else {
        return Err(format!(
            "Expected a {} subtitle document.",
            format.to_uppercase()
        ));
    }
    Ok(cues)
}

fn collect_ttml(
    node: Node<'_, '_>,
    base: u64,
    limit: u64,
    clock: Clock,
    depth: u8,
    cues: &mut Vec<Cue>,
) -> Option<u64> {
    if depth >= 32 {
        return None;
    }
    let offset = |key| attribute(node, key).map_or(Some(None), |v| clock.time(v).map(Some));
    let start = base.saturating_add(offset("begin")?.unwrap_or(0));
    let mut end = limit;
    if let Some(value) = offset("end")? {
        end = end.min(base.saturating_add(value));
    }
    if let Some(value) = offset("dur")? {
        end = end.min(start.saturating_add(value));
    }
    if start >= end {
        return None;
    }
    if node.has_tag_name("p") {
        if end < u64::MAX {
            cue(cues, (start, end), caption_text(node));
        }
    } else {
        let sequential = attribute(node, "timeContainer") == Some("seq");
        let mut next = start;
        for child in node
            .children()
            .filter(|child| child.has_tag_name("p") || child.has_tag_name("div"))
        {
            let done = collect_ttml(child, next, end, clock, depth + 1, cues);
            if sequential && let Some(done) = done {
                next = done;
            }
        }
        if sequential && end == u64::MAX {
            return Some(next);
        }
    }
    Some(end)
}

fn caption_text(node: Node<'_, '_>) -> String {
    let mut raw = String::new();
    for child in node.descendants().skip(1) {
        if child.has_tag_name("br") {
            raw.push('\n');
        } else if child.is_text()
            && let Some(text) = child.text()
        {
            raw.extend(
                text.chars()
                    .map(|c| if c.is_ascii_whitespace() { ' ' } else { c }),
            );
        }
    }
    raw.lines()
        .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

const EBU_CHARSETS: [&str; 5] = [
    "�¡¢£$¥#§¤‘“«←↑→↓°±²³×µ¶·÷’”»¼½¾¿����������������—¹®©™♪������⅛⅜⅝⅞ΩÆÐªĦ�ĲĿŁØŒºÞŦŊŉĸæđðħıĳŀłøœßþŧŋ�",
    "\u{a0}ЁЂЃЄЅІЇЈЉЊЋЌ\u{ad}ЎЏАБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдежзийклмнопрстуфхцчшщъыьэюя№ёђѓєѕіїјљњћќ§ўџ",
    "\u{a0}���¤�������،\u{ad}�������������؛���؟�ءآأؤإئابةتثجحخدذرزسشصضطظعغ�����ـفقكلمنهوىيًٌٍَُِّْ�������������",
    "\u{a0}‘’£€₯¦§¨©ͺ«¬\u{ad}�―°±²³΄΅Ά·ΈΉΊ»Ό½ΎΏΐΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡ�ΣΤΥΦΧΨΩΪΫάέήίΰαβγδεζηθικλμνξοπρςστυφχψωϊϋόύώ�",
    "\u{a0}�¢£¤¥¦§¨©×«¬\u{ad}®¯°±²³´µ¶·¸¹÷»¼½¾��������������������������������‗אבגדהוזחטיךכלםמןנסעףפץצקרשת��\u{200e}\u{200f}�",
];

fn ebu_stl(bytes: &[u8]) -> Result<Vec<Cue>, String> {
    let invalid = || "Invalid or truncated EBU STL captions.".to_owned();
    let (header, blocks) = bytes.split_at_checked(1024).ok_or_else(invalid)?;
    let fps = if &header[3..11] == b"STL25.01" {
        25
    } else {
        30
    };
    let clock = |v: &[u8]| {
        let [h, m, s, f]: [u8; 4] = v.try_into().ok()?;
        if m >= 60 || s >= 60 || u64::from(f) >= fps {
            return None;
        }
        let whole = (u64::from(h) * 3600 + u64::from(m) * 60 + u64::from(s)) * 1000;
        Some(whole + u64::from(f) * 1000 / fps)
    };
    let num = |v: &[u8]| std::str::from_utf8(v).ok()?.trim().parse::<usize>().ok();
    let count = num(&header[238..243]).ok_or_else(invalid)?;
    let data = blocks
        .get(..count.checked_mul(128).ok_or_else(invalid)?)
        .ok_or_else(invalid)?;
    let charset = num(&header[12..14])
        .filter(|&n| n < EBU_CHARSETS.len())
        .ok_or("Unsupported EBU STL character code table.")?;
    let table = EBU_CHARSETS[charset].chars().collect::<Vec<_>>();
    let origin = header[256..264]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|v| u8::try_from(num(v)?).ok())
        .collect::<Option<Vec<_>>>()
        .and_then(|v| clock(&v))
        .unwrap_or_default();
    let mut cues = Vec::new();
    let mut current = None;
    let mut text = String::new();
    let mut accent = None;
    for block in data.as_chunks::<128>().0 {
        if block[15] != 0 || (0xf0..=0xfe).contains(&block[3]) {
            continue;
        }
        if current.is_none_or(|(id, _)| id != &block[..3]) {
            current = clock(&block[5..9])
                .zip(clock(&block[9..13]))
                .map(|(start, end)| {
                    (
                        &block[..3],
                        (start.saturating_sub(origin), end.saturating_sub(origin)),
                    )
                });
            text.clear();
            accent = None;
        }
        for &byte in &block[16..] {
            let ch = match byte {
                0x8f => break, // padding
                0x8a => '\n',
                0x20..=0x7e => char::from(byte),
                0xc1..=0xcf if charset == 0 => {
                    accent = [
                        '\u{300}', '\u{301}', '\u{302}', '\u{303}', '\u{304}', '\u{306}',
                        '\u{307}', '\u{308}', '\0', '\u{30a}', '\u{327}', '\0', '\u{30b}',
                        '\u{328}', '\u{30c}',
                    ]
                    .get(usize::from(byte - 0xc1))
                    .copied()
                    .filter(|&mark| mark != '\0');
                    continue;
                }
                0xa0..=0xff => table.get(usize::from(byte - 0xa0)).copied().unwrap_or('�'),
                _ => continue, // positioning and style controls
            };
            text.push(ch);
            if let Some(mark) = accent.take() {
                text.push(mark);
            }
        }
        if block[3] == 0xff
            && let Some((_, times)) = current.take()
        {
            cue(&mut cues, times, std::mem::take(&mut text));
        }
    }
    Ok(cues)
}

fn write_vtt(out: &mut impl Write, cues: &[Cue]) -> std::io::Result<()> {
    let clock = |ms| {
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    writeln!(out, "WEBVTT\n")?;
    for cue in cues {
        writeln!(out, "{} --> {}", clock(cue.start), clock(cue.end))?;
        for line in cue.text.lines().filter(|line| !line.trim().is_empty()) {
            for ch in line.chars() {
                match ch {
                    '&' => out.write_all(b"&amp;")?,
                    '<' => out.write_all(b"&lt;")?,
                    '>' => out.write_all(b"&gt;")?,
                    _ if !ch.is_control() => write!(out, "{ch}")?,
                    _ => {}
                }
            }
            writeln!(out)?;
        }
        writeln!(out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ttml_clock_frame_and_relative_times() {
        let input = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttp="http://www.w3.org/ns/ttml#parameter"
                          ttp:frameRate="25"><body begin="1s"><div timeContainer="seq">
  <p begin="00:00:00:10" dur="30f">First &amp; &lt;last&gt;<br/><span>Second</span></p>
  <p begin="500ms" dur="2s">Third</p></div></body></tt>"#;
        let cues = xml_captions(input, "ttml").unwrap();
        assert_eq!(
            cues[0],
            Cue {
                start: 1400,
                end: 2600,
                text: "First & <last>\nSecond".into()
            }
        );
        assert_eq!((cues[1].start, cues[1].end), (3100, 5100));
        let mut out = Vec::new();
        write_vtt(&mut out, &cues).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("First &amp; &lt;last&gt;")
        );
    }

    #[test]
    fn reads_usf_text_and_rejects_entity_expansion() {
        let input = r#"<USFSubtitles><subtitles><subtitle start="00:00:01.000" stop="00:00:02.250">
                     <text>Caption</text></subtitle></subtitles></USFSubtitles>"#;
        let cues = xml_captions(input, "usf").unwrap();
        assert_eq!(
            cues,
            [Cue {
                start: 1000,
                end: 2250,
                text: "Caption".into()
            }]
        );
        assert!(
            xml_captions(
                &format!("<!DOCTYPE USFSubtitles [<!ENTITY x 'caption'>]>{input}"),
                "usf"
            )
            .is_err()
        );
    }

    #[test]
    fn reads_binary_stl_timing_and_continuations() {
        let mut file = vec![b' '; 1024];
        file[..16].copy_from_slice(b"850STL25.0110000");
        file[238..243].copy_from_slice(b"00002");
        file[256..264].copy_from_slice(b"01000000");
        let mut block = [0; 128];
        block[5..13].copy_from_slice(&[1, 0, 0, 10, 1, 0, 1, 0]);
        block[16..].fill(0x8f);
        block[16..21].copy_from_slice(b"Test\x8a");
        file.extend(block);
        block[3] = 0xff;
        block[16..21].copy_from_slice(b"Caf\xc2e");
        file.extend(block);
        let cues = ebu_stl(&file).unwrap();
        assert_eq!(
            cues,
            [Cue {
                start: 400,
                end: 1000,
                text: "Test\nCafe\u{301}".into()
            }]
        );
        assert!(ebu_stl(&file[..file.len() - 1]).is_err());
        assert!(EBU_CHARSETS.iter().all(|table| table.chars().count() == 96));
    }
}
