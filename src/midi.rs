//! Render Standard MIDI to a temporary seekable WAV off the player thread.
use rustysynth::{MidiFile, MidiFileSequencer, SoundFont, Synthesizer, SynthesizerSettings};
use std::{
    env, fs,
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
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mid") || ext.eq_ignore_ascii_case("midi"))
        .then_some(path)
}

pub struct Job {
    cancel: Arc<AtomicBool>,
    result: Receiver<Rendered>,
}

impl Job {
    pub fn start(path: PathBuf) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancel);
        let (send, result) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("coffee-midi".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| render_file(&path, &token))
                    .unwrap_or_else(|_| Err("Couldn’t synthesize this MIDI file.".into()));
                let _ = send.send(result);
            })
            .map_err(|error| format!("Couldn’t start MIDI playback: {error}"))?;
        Ok(Self { cancel, result })
    }

    pub fn take_result(&self) -> Option<Rendered> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("MIDI synthesis ended unexpectedly.".into()))
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn read_file(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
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
            "not a regular file, or larger than the playback limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("larger than the playback limit"));
    }
    Ok(bytes)
}

fn sound_font() -> Result<Arc<SoundFont>, String> {
    static FONT: OnceLock<Result<Arc<SoundFont>, String>> = OnceLock::new();
    FONT.get_or_init(|| {
        let custom = env::var_os("COFFEE_SOUNDFONT");
        let bytes = custom
            .as_ref()
            .map(|path| {
                read_file(Path::new(path), FONT_LIMIT)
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
    let bytes = read_file(path, MIDI_LIMIT)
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
    validate(bytes, cancel)?;
    MidiFile::new(&mut &bytes[..])
        .map(Arc::new)
        .map_err(|error| format!("Invalid Standard MIDI file: {error}"))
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
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((length + 36).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    header.extend(RATE.to_le_bytes());
    header.extend((RATE * 4).to_le_bytes());
    header.extend(b"\x04\0\x10\0data");
    header.extend(length.to_le_bytes());
    output.write_all(&header).map_err(write_error)?;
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
}
