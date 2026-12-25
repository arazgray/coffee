//! Ogg Kate captions are timed text. Use the optional libkate CLI to
//! extract a local track without transcoding the accompanying audio or video.
use std::{env, io::Read, path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};
use tempfile::NamedTempFile;

const PROBE_BYTES: u64 = 256 * 1024;
const SIZE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

fn file(path: &Path) -> Option<std::fs::File> {
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    let file = open.open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= SIZE_LIMIT).then_some(file)
}

pub fn has_captions(path: &Path) -> bool {
    if !path.is_absolute()
        || !path.extension().is_some_and(|extension| {
            ["ogg", "ogv", "oga", "ogx", "kate"]
                .iter()
                .any(|ext| extension.eq_ignore_ascii_case(ext))
        })
    {
        return false;
    }
    let Some(file) = file(path) else { return false };
    let mut data = Vec::new();
    file.take(PROBE_BYTES).read_to_end(&mut data).is_ok() && kate_bos(&data)
}

fn kate_bos(mut bytes: &[u8]) -> bool {
    while let Some((header, rest)) = bytes.split_at_checked(27) {
        // All stream-identification pages in an Ogg chain precede data.
        if &header[..5] != b"OggS\0" || header[5] & 2 == 0 {
            return false;
        }
        let Some((sizes, rest)) = rest.split_at_checked(usize::from(header[26])) else {
            return false;
        };
        let length = sizes.iter().map(|&n| usize::from(n)).sum();
        let Some((page, remaining)) = rest.split_at_checked(length) else {
            return false;
        };
        if sizes.first().is_some_and(|&length| length >= 9) && page.starts_with(b"\x80kate\0\0\0\0")
        {
            return true;
        }
        bytes = remaining;
    }
    false
}

pub fn prepare(path: &Path, cancelled: &AtomicBool) -> Result<NamedTempFile, String> {
    let output = tempfile::Builder::new()
        .prefix("coffee-kate-")
        .suffix(".srt")
        .tempfile()
        .map_err(|error| error.to_string())?;
    let decoder = env::var_os("COFFEE_KATEDEC").unwrap_or_else(|| "katedec".into());
    crate::media_helper::run(
        Command::new(decoder)
            .args(["-t", "srt", "-o"])
            .arg(output.path())
            .arg(path),
        "katedec",
        Duration::from_secs(90),
        cancelled,
    )?;
    if !output.path().metadata().is_ok_and(|meta| meta.len() > 0) {
        return Err("katedec found no usable text captions.".into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_only_a_kate_identification_packet_on_an_ogg_bos_page() {
        let mut page = [0; 27].to_vec();
        page[..4].copy_from_slice(b"OggS");
        page[5] = 2;
        page[26] = 1;
        page.extend(b"\x09\x80kate\0\0\0\0");
        assert!(kate_bos(&page));
        assert!(!kate_bos(&page[..page.len() - 1]));
        page[5] = 0;
        assert!(!kate_bos(&page));
    }
}
