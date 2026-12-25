//! Render Standard MIDI and tracker audio to a seekable WAV off the player thread.
use rustysynth::{MidiFile, MidiFileSequencer, SoundFont, Synthesizer, SynthesizerSettings};
use std::{
    env,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

const BUILTIN: &[u8] = include_bytes!("../assets/Coffee-GM.sf2");
const MIDI_LIMIT: u64 = 8 * 1024 * 1024;
const FONT_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_EVENTS: usize = 300_000;
const MAX_TRACKS: u16 = 256;
const MAX_SECONDS: f64 = 30.0 * 60.0;
const RATE: u32 = 44_100;
const BLOCK: usize = 4096;

type Rendered = Result<tempfile::NamedTempFile, String>;

pub fn local_path(input: &str) -> Option<&Path> {
    let path = Path::new(input);
    if !path.is_absolute() && input.contains("://") {
        return None;
    }
    path.extension()
        .is_some_and(|ext| {
            ["mid", "midi", "rmi"]
                .iter()
                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
                || (ext.eq_ignore_ascii_case("mus") && is_dmx_mus(path))
        })
        .then_some(path)
}

fn is_dmx_mus(path: &Path) -> bool {
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    open.open(path).is_ok_and(|mut file| {
        let mut magic = [0; 4];
        file.metadata().is_ok_and(|meta| meta.is_file())
            && file.read_exact(&mut magic).is_ok()
            && &magic == b"MUS\x1a"
    })
}

pub struct Job {
    cancel: Arc<AtomicBool>,
    result: Receiver<Rendered>,
}

impl Job {
    pub fn start(path: PathBuf) -> Result<Self, String> {
        let is_tracker = path.to_str().and_then(crate::tracker::local_path).is_some();
        let is_sid = path.to_str().and_then(crate::sid::local_path).is_some();
        let format = if is_tracker {
            "tracker"
        } else if is_sid {
            "SID"
        } else {
            "MIDI"
        };
        Self::spawn(format, move |token| {
            if is_tracker {
                crate::tracker::render_file(&path, token)
            } else if is_sid {
                crate::sid::render(&path, token)
            } else {
                render_file(&path, token)
            }
        })
    }

    pub fn spawn(
        format: &'static str,
        worker: impl FnOnce(&AtomicBool) -> Rendered + Send + std::panic::UnwindSafe + 'static,
    ) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancel);
        let (send, result) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("coffee-prepare-source".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(move || worker(&token))
                    .unwrap_or_else(|_| Err(format!("Couldn’t render this {format} file.")));
                let _ = send.send(result);
            })
            .map_err(|error| format!("Couldn’t start {format} playback: {error}"))?;
        Ok(Self { cancel, result })
    }

    pub fn take_result(&self) -> Option<Rendered> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Media preparation ended unexpectedly.".into()))
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn sound_font() -> Result<Arc<SoundFont>, String> {
    static FONT: OnceLock<Result<Arc<SoundFont>, String>> = OnceLock::new();
    FONT.get_or_init(|| {
        let custom = env::var_os("COFFEE_SOUNDFONT");
        let bytes = custom
            .as_ref()
            .map(|path| {
                crate::library::read_bounded(Path::new(path), FONT_LIMIT)
                    .map_err(|error| format!("Can’t open COFFEE_SOUNDFONT: {error}"))
            })
            .transpose()?;
        SoundFont::new(&mut bytes.as_deref().unwrap_or(BUILTIN))
            .map(Arc::new)
            .map_err(|error| format!("Couldn’t load the MIDI SoundFont: {error}"))
    })
    .clone()
}

fn render_file(path: &Path, cancel: &AtomicBool) -> Rendered {
    let bytes = crate::library::read_bounded(path, MIDI_LIMIT)
        .map_err(|error| format!("Couldn’t read the MIDI file: {error}"))?;
    let midi = parse(&bytes, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("MIDI playback cancelled.".into());
    }
    let font = sound_font()?;
    let mut file = tempfile::Builder::new()
        .prefix("coffee-midi-")
        .suffix(".wav")
        .tempfile()
        .map_err(|error| format!("Couldn’t create a temporary MIDI audio file: {error}"))?;
    render(&midi, &font, BufWriter::new(file.as_file_mut()), cancel)?;
    Ok(file)
}

fn parse(bytes: &[u8], cancel: &AtomicBool) -> Result<Arc<MidiFile>, String> {
    let converted;
    let bytes = if bytes.starts_with(b"MUS\x1a") {
        converted = mus_midi(bytes, cancel).ok_or("Invalid or truncated DMX MUS score.")?;
        &converted
    } else {
        midi_payload(bytes)?
    };
    validate(bytes, cancel)?;
    MidiFile::new(&mut &bytes[..])
        .map(Arc::new)
        .map_err(|error| format!("Invalid Standard MIDI file: {error}"))
}

fn mus_midi(bytes: &[u8], cancel: &AtomicBool) -> Option<Vec<u8>> {
    const CONTROLS: [u8; 15] = [0, 0, 1, 7, 10, 11, 91, 93, 64, 67, 120, 123, 126, 127, 121];
    let field = |offset: usize| {
        Some(usize::from(u16::from_le_bytes(
            bytes.get(offset..offset + 2)?.try_into().ok()?,
        )))
    };
    let size = field(4)?;
    let start = field(6)?;
    let channels = field(8)?;
    if channels > 15 || start < 16 + field(12)? * 2 {
        return None;
    }
    let mut score = bytes.get(start..start + size)?;
    // Standard MIDI's initial tempo is 120 bpm. 70 pulses per beat at
    // that tempo reproduce the DMX clock of 140 ticks per second.
    let mut midi = b"MThd\0\0\0\x06\0\0\0\x01\0\x46MTrk\0\0\0\0".to_vec();
    let mut volumes = [64; 16];
    let mut delay = 0u32;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let event = byte(&mut score)?;
        let channel = event & 15;
        let index = usize::from(channel);
        let channel = match channel {
            15 => 9,
            9..=14 => channel + 1,
            _ => channel,
        };
        let mut message = [0; 3];
        let len = match (event >> 4) & 7 {
            0 => {
                message = [0x80 | channel, byte(&mut score)? & 127, 0];
                3
            }
            1 => {
                let note = byte(&mut score)?;
                if note & 128 != 0 {
                    volumes[index] = byte(&mut score)?.min(127);
                }
                message = [0x90 | channel, note & 127, volumes[index]];
                3
            }
            2 => {
                let pitch = byte(&mut score)?;
                message = [0xe0 | channel, (pitch & 1) << 6, pitch >> 1];
                3
            }
            3 => {
                let controller = usize::from(byte(&mut score)?);
                if !(10..=14).contains(&controller) {
                    return None;
                }
                let value = if controller == 12 {
                    channels as u8 + 1
                } else {
                    0
                };
                message = [0xb0 | channel, CONTROLS[controller], value];
                3
            }
            4 => {
                let controller = usize::from(byte(&mut score)?);
                let value = byte(&mut score)?.min(127);
                match controller {
                    0 => {
                        message = [0xc0 | channel, value, 0];
                        2
                    }
                    1..=9 => {
                        message = [0xb0 | channel, CONTROLS[controller], value];
                        3
                    }
                    _ => return None,
                }
            }
            5 => 0,
            6 => {
                write_delta(&mut midi, delay)?;
                midi.extend([0xff, 0x2f, 0]);
                let track_len = (midi.len() - 22) as u32;
                midi[18..22].copy_from_slice(&track_len.to_be_bytes());
                return Some(midi);
            }
            _ => return None,
        };
        if len != 0 {
            write_delta(&mut midi, delay)?;
            midi.extend(&message[..len]);
            delay = 0;
        }
        if event & 128 != 0 {
            delay = delay.checked_add(variable(&mut score)?)?;
        }
    }
}

fn write_delta(out: &mut Vec<u8>, mut delta: u32) -> Option<()> {
    if delta > 0x0fff_ffff {
        return None;
    }
    let mut bytes = [0; 4];
    let mut first = 3;
    bytes[first] = (delta & 127) as u8;
    delta >>= 7;
    while delta != 0 {
        first -= 1;
        bytes[first] = ((delta & 127) | 128) as u8;
        delta >>= 7;
    }
    out.extend(&bytes[first..]);
    Some(())
}

fn midi_payload(bytes: &[u8]) -> Result<&[u8], String> {
    if !bytes.starts_with(b"RIFF") {
        return Ok(bytes);
    }
    let invalid = || "Invalid RIFF MIDI file.".to_owned();
    let (riff, body) = bytes.split_at_checked(8).ok_or_else(invalid)?;
    let size = u32::from_le_bytes(riff[4..].try_into().unwrap()) as usize;
    let mut chunks = body
        .get(..size)
        .and_then(|body| body.strip_prefix(b"RMID"))
        .ok_or_else(invalid)?;
    while let Some((header, rest)) = chunks.split_at_checked(8) {
        let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        let (payload, remainder) = rest.split_at_checked(size).ok_or_else(invalid)?;
        chunks = remainder.get((size & 1)..).ok_or_else(invalid)?;
        if &header[..4] == b"data" {
            return Ok(payload);
        }
    }
    Err(invalid())
}

fn validate(bytes: &[u8], cancel: &AtomicBool) -> Result<(), String> {
    let invalid = || "Invalid Standard MIDI file.".to_owned();
    let Some((header, mut input)) = bytes.split_at_checked(14) else {
        return Err(invalid());
    };
    if &header[..8] != b"MThd\0\0\0\x06" {
        return Err(invalid());
    }
    let format = u16::from_be_bytes([header[8], header[9]]);
    let tracks = u16::from_be_bytes([header[10], header[11]]);
    let division = u16::from_be_bytes([header[12], header[13]]);
    if format > 1 || (format == 0 && tracks != 1) || !(1..=MAX_TRACKS).contains(&tracks) {
        return Err(
            "MIDI playback supports Standard MIDI formats 0 and 1 with up to 256 tracks.".into(),
        );
    }
    if !(1..=0x7fff).contains(&division) {
        return Err("This MIDI file uses unsupported SMPTE timing.".into());
    }
    let mut events = 0;
    for _ in 0..tracks {
        let (chunk, rest) = input.split_at_checked(8).ok_or_else(invalid)?;
        if &chunk[..4] != b"MTrk" {
            return Err(invalid());
        }
        let size = u32::from_be_bytes(chunk[4..].try_into().unwrap()) as usize;
        let (track, rest) = rest.split_at_checked(size).ok_or_else(invalid)?;
        validate_track(track, &mut events, cancel)?;
        input = rest;
    }
    Ok(())
}

fn byte(input: &mut &[u8]) -> Option<u8> {
    let (&byte, rest) = input.split_first()?;
    *input = rest;
    Some(byte)
}

fn variable(input: &mut &[u8]) -> Option<u32> {
    let mut value = 0;
    for _ in 0..4 {
        let ch = byte(input)?;
        value = (value << 7) | u32::from(ch & 0x7f);
        if ch < 128 {
            return Some(value);
        }
    }
    None
}

fn validate_track(mut input: &[u8], events: &mut usize, cancel: &AtomicBool) -> Result<(), String> {
    let invalid = || "Invalid or truncated Standard MIDI track.".to_owned();
    let mut tick = 0i32;
    let mut running = 0;
    loop {
        if *events >= MAX_EVENTS || cancel.load(Ordering::Relaxed) {
            return Err("The MIDI file is too complex, or playback was cancelled.".into());
        }
        *events += 1;
        let delta = variable(&mut input).ok_or_else(invalid)?;
        tick = tick.checked_add(delta as i32).ok_or_else(invalid)?;
        // The synthesizer uses i32::MAX as an end-of-track sentinel.
        if tick == i32::MAX {
            return Err(invalid());
        }
        let first = *input.first().ok_or_else(invalid)?;
        let status = if first >= 128 {
            byte(&mut input).unwrap()
        } else {
            running
        };
        match status {
            0x80..=0xef => {
                running = status;
                let count = if matches!(status & 0xf0, 0xc0 | 0xd0) {
                    1
                } else {
                    2
                };
                let (data, rest) = input.split_at_checked(count).ok_or_else(invalid)?;
                if data.iter().any(|&value| value >= 128) {
                    return Err(invalid());
                }
                input = rest;
            }
            0xff | 0xf0 | 0xf7 => {
                let meta = if status == 0xff {
                    Some(byte(&mut input).ok_or_else(invalid)?)
                } else {
                    None
                };
                let size = variable(&mut input).ok_or_else(invalid)? as usize;
                let (data, rest) = input.split_at_checked(size).ok_or_else(invalid)?;
                if meta == Some(0x2f) {
                    return if size == 0 { Ok(()) } else { Err(invalid()) };
                }
                if meta == Some(0x51) && (size != 3 || data == [0, 0, 0]) {
                    return Err(invalid());
                }
                input = rest;
            }
            _ => return Err(invalid()),
        }
    }
}

fn render(
    midi: &Arc<MidiFile>,
    font: &Arc<SoundFont>,
    mut output: impl Write,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let seconds = midi.get_length();
    if !seconds.is_finite() || !(0.0..=MAX_SECONDS).contains(&seconds) {
        return Err("This MIDI performance exceeds the 30-minute playback limit.".into());
    }
    let frames = ((seconds + 0.75) * f64::from(RATE)).ceil() as usize;
    let length = (frames * 4) as u32;
    let mut settings = SynthesizerSettings::new(RATE as i32);
    settings.maximum_polyphony = 64;
    let mut synth = Synthesizer::new(font, &settings).map_err(|error| error.to_string())?;
    synth.set_master_volume(0.45);
    let mut sequencer = MidiFileSequencer::new(synth);
    sequencer.play(midi, false);
    let write_error = |error| format!("Couldn’t write synthesized MIDI audio: {error}");
    wav_header(&mut output, RATE, length).map_err(write_error)?;
    let (mut left, mut right) = (vec![0.0_f32; BLOCK], vec![0.0_f32; BLOCK]);
    let mut pcm = Vec::with_capacity(BLOCK * 4);
    let mut remaining = frames;
    while remaining > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err("MIDI playback cancelled.".into());
        }
        let count = remaining.min(BLOCK);
        sequencer.render(&mut left[..count], &mut right[..count]);
        pcm.clear();
        for (a, b) in left[..count].iter().zip(&right[..count]) {
            for value in [a, b] {
                let sample = (value.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                pcm.extend(sample.to_le_bytes());
            }
        }
        output.write_all(&pcm).map_err(write_error)?;
        remaining -= count;
    }
    output.flush().map_err(write_error)
}

pub fn wav_header(mut output: impl Write, rate: u32, length: u32) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((length + 36).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    header.extend(rate.to_le_bytes());
    header.extend((rate * 4).to_le_bytes());
    header.extend(b"\x04\0\x10\0data");
    header.extend(length.to_le_bytes());
    output.write_all(&header)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const ONE_NOTE: &[u8] = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk\0\0\0\x13\
        \0\xc0\0\0\x90\x3c\x64\0\x99\x24\x64\x60\x80\x3c\0\0\xff\x2f\0";

    #[test]
    fn builtin_font_provides_all_programs_and_renders_real_audio() {
        let mut bytes = BUILTIN;
        let font = Arc::new(SoundFont::new(&mut bytes).unwrap());
        assert_eq!(font.get_presets().len(), 129);
        let cancel = AtomicBool::new(false);
        let midi = parse(ONE_NOTE, &cancel).unwrap();
        let mut wave = Vec::new();
        render(&midi, &font, &mut wave, &cancel).unwrap();
        assert_eq!(&wave[..4], b"RIFF");
        assert_eq!(&wave[36..40], b"data");
        assert!(wave[44..].iter().any(|&byte| byte != 0));
    }

    #[test]
    fn rejects_truncated_tracks_and_extreme_deltas_before_synthesis() {
        let cancel = AtomicBool::new(false);
        assert!(parse(&ONE_NOTE[..ONE_NOTE.len() - 1], &cancel).is_err());
        let mut empty = ONE_NOTE.to_vec();
        empty[11] = 0;
        assert!(parse(&empty, &cancel).is_err());
        let mut bad_delta = ONE_NOTE.to_vec();
        bad_delta[22..27].copy_from_slice(&[0x81; 5]);
        assert!(parse(&bad_delta, &cancel).is_err());
    }

    #[test]
    fn riff_midi_skips_padded_chunks_and_rejects_out_of_range_lengths() {
        let mut body = b"RMIDjunk\x01\0\0\0Z\0data".to_vec();
        body.extend((ONE_NOTE.len() as u32).to_le_bytes());
        body.extend(ONE_NOTE);
        if ONE_NOTE.len() % 2 != 0 {
            body.push(0);
        }
        let mut riff = b"RIFF".to_vec();
        riff.extend((body.len() as u32).to_le_bytes());
        riff.extend(body);
        let cancel = AtomicBool::new(false);
        assert_eq!(midi_payload(&riff).unwrap(), ONE_NOTE);
        assert!(parse(&riff, &cancel).is_ok());
        assert!(parse(&riff[..riff.len() - 1], &cancel).is_err());
        riff[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&riff, &cancel).is_err());
    }

    #[test]
    fn format_one_uses_the_tempo_track_and_running_status() {
        let mut midi = b"MThd\0\0\0\x06\0\x01\0\x02\0\x60".to_vec();
        let tempo: &[u8] = b"\0\xff\x51\x03\x07\xa1\x20\x60\xff\x51\x03\x03\xd0\x90\x60\xff\x2f\0";
        let notes: &[u8] = b"\0\x90\x3c\x64\x60\x40\x60\x60\x3c\0\0\x40\0\0\xff\x2f\0";
        for track in [tempo, notes] {
            midi.extend(b"MTrk");
            midi.extend((track.len() as u32).to_be_bytes());
            midi.extend(track);
        }
        let midi = parse(&midi, &AtomicBool::new(false)).unwrap();
        assert!((midi.get_length() - 0.75).abs() < 0.001);
    }

    #[test]
    fn dmx_mus_uses_its_clock_and_maps_percussion_without_colliding() {
        let score = [
            0x40,
            0,
            8, // program change
            0x1f,
            0x80 | 36,
            90, // percussion
            0x90,
            0x80 | 60,
            87,
            70, // note and half a second
            0x00,
            60,
            0x60, // release and end
        ];
        let mut mus = b"MUS\x1a".to_vec();
        mus.extend((score.len() as u16).to_le_bytes());
        mus.extend([16, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        mus.extend(score);
        let cancel = AtomicBool::new(false);
        let midi = mus_midi(&mus, &cancel).unwrap();
        assert!(midi[22..].starts_with(&[0, 0xc0, 8, 0, 0x99, 36, 90]));
        assert!((parse(&mus, &cancel).unwrap().get_length() - 0.5).abs() < 0.001);
        assert!(parse(&mus[..mus.len() - 1], &cancel).is_err());
        assert!(mus_midi(&mus, &AtomicBool::new(true)).is_none());
    }
}
