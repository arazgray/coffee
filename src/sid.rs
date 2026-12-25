//! Develop a Commodore 64 SID tune with the optional sidplayfp emulator.
use std::{
    env, ffi::OsString, fs, io::Read, path::Path, process::Command, sync::atomic::AtomicBool,
    time::Duration,
};

const MAX_SID_BYTES: u64 = 1024 * 1024;

pub fn local_path(input: &str) -> Option<&Path> {
    let path = Path::new(input);
    if !path.is_absolute() && input.contains("://") {
        return None;
    }
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sid"))
        .then_some(path)
}

pub fn render(path: &Path, cancelled: &AtomicBool) -> Result<tempfile::NamedTempFile, String> {
    let data = crate::library::read_bounded(path, MAX_SID_BYTES)
        .map_err(|error| format!("Couldn’t open the SID tune: {error}"))?;
    if !matches!(data.get(..4), Some(b"PSID" | b"RSID")) {
        return Err("Expected a Commodore 64 PSID or RSID tune.".into());
    }
    let source = std::path::absolute(path).map_err(|error| error.to_string())?;
    let output = tempfile::Builder::new()
        .prefix("coffee-sid-")
        .suffix(".wav")
        .tempfile()
        .map_err(|error| error.to_string())?;
    let mut destination = OsString::from("-w");
    destination.push(output.path());
    let length = env::var("COFFEE_SID_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .map_or(120, |seconds| seconds.clamp(1, 600));
    // Prefer the tune's default subtune. Render to a bounded seekable WAV
    // rather than passing control of playback to the external player.
    let emulator = env::var_os("COFFEE_SIDPLAYFP").unwrap_or_else(|| "sidplayfp".into());
    crate::media_helper::run(
        Command::new(emulator)
            .args(["-q", "-os", "--info", &format!("-t{length}")])
            .arg(destination)
            .arg(source),
        "sidplayfp",
        Duration::from_secs(120),
        cancelled,
    )?;
    let mut header = [0; 12];
    let mut wav = fs::File::open(output.path()).map_err(|error| error.to_string())?;
    if !wav.metadata().is_ok_and(|meta| meta.len() > 44)
        || wav.read_exact(&mut header).is_err()
        || &header[..4] != b"RIFF"
        || &header[8..] != b"WAVE"
    {
        return Err("sidplayfp did not produce a playable WAV.".into());
    }
    Ok(output)
}
