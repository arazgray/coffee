//! Portable tracker playback, independent of FFmpeg's optional tracker demuxers.
use std::{
    io::{BufWriter, Seek, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use xmrs::core::module::Module;
use xmrsplayer::xmrsplayer::XmrsPlayer;

const RATE: u32 = 44_100;
const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_FRAMES: u32 = RATE * 30 * 60;

pub fn local_path(input: &str) -> Option<&Path> {
    let path = Path::new(input);
    if !path.is_absolute() && input.contains("://") {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    ["mod", "xm", "s3m", "it"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
        .then_some(path)
}

pub fn render_file(path: &Path, cancelled: &AtomicBool) -> Result<NamedTempFile, String> {
    let error = |e: std::io::Error| format!("Tracker audio: {e}");
    let bytes = crate::library::read_bounded(path, MAX_FILE).map_err(error)?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let module = match extension.to_ascii_lowercase().as_str() {
        "mod" => Module::load_mod(&bytes),
        "xm" => Module::load_xm(&bytes),
        "s3m" => Module::load_s3m(&bytes),
        "it" => Module::load_it(&bytes),
        _ => return Err("Unknown tracker format.".into()),
    }
    .map_err(|e| format!("Couldn’t read this tracker module: {e}"))?;
    let mut player = XmrsPlayer::new(&module, RATE, 0);
    player.set_max_loop_count(1);
    let mut file = tempfile::Builder::new()
        .prefix("coffee-tracker-")
        .suffix(".wav")
        .tempfile()
        .map_err(error)?;
    let mut wav = BufWriter::new(file.as_file_mut());
    crate::midi::wav_header(&mut wav, RATE, 0).map_err(error)?;
    let start = Instant::now();
    let mut total = 0u32;
    let mut pcm = Vec::with_capacity(4096 * 4);
    loop {
        if cancelled.load(Relaxed) {
            return Err("Tracker playback cancelled.".into());
        }
        if total >= MAX_FRAMES || start.elapsed() >= Duration::from_secs(30) {
            return Err("Tracker module exceeds the playback or render time limit.".into());
        }
        pcm.clear();
        for _ in 0..(MAX_FRAMES - total).min(4096) {
            let Some((l, r)) = player.sample(true) else {
                break;
            };
            pcm.extend_from_slice(&l.to_le_bytes());
            pcm.extend_from_slice(&r.to_le_bytes());
        }
        if pcm.is_empty() {
            break;
        }
        total += (pcm.len() / 4) as u32;
        wav.write_all(&pcm).map_err(error)?;
    }
    if total == 0 {
        return Err("Tracker module contains no playable audio.".into());
    }
    wav.rewind().map_err(error)?;
    crate::midi::wav_header(&mut wav, RATE, total * 4).map_err(error)?;
    wav.flush().map_err(error)?;
    drop(wav);
    Ok(file)
}
