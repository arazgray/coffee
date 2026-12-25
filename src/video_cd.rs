//! Extract one VCD or SVCD sequence with GNU VCDImager, then play its MPEG in libmpv.
use std::{env, fs, path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};

const CD_IMAGE_LIMIT: u64 = 1024 * 1024 * 1024;

pub fn extract(
    track: u8,
    source: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<tempfile::NamedTempFile, String> {
    let workspace = tempfile::Builder::new()
        .prefix("coffee-vcd-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let helper = env::var_os("COFFEE_VCDXRIP").unwrap_or_else(|| "vcdxrip".into());
    let mut program = Command::new(helper);
    program
        .current_dir(workspace.path())
        .args([
            "--quiet",
            "--nofiles",
            "--nosegments",
            "--no-command-comment",
        ])
        .arg(format!("--track={track}"));
    match source {
        None => program.arg("--cdrom-device"),
        Some(path) => {
            let image = path
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("bin"));
            if image {
                if !path.metadata().is_ok_and(|meta| {
                    meta.is_file() && meta.len() > 0 && meta.len() <= CD_IMAGE_LIMIT
                }) {
                    return Err("Choose a readable Video CD BIN image smaller than 1 GiB.".into());
                }
            } else if !optical_drive(path) {
                return Err("Choose a Video CD BIN image or an optical drive.".into());
            }
            let mut argument = std::ffi::OsString::from(if image {
                "--bin-file="
            } else {
                "--cdrom-device="
            });
            argument.push(path);
            program.arg(argument)
        }
    };
    crate::media_helper::run(&mut program, "vcdxrip", Duration::from_secs(180), cancel)?;
    let source = workspace.path().join(format!("avseq{track:02}.mpg"));
    if !source
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= CD_IMAGE_LIMIT)
    {
        return Err(format!("No playable Video CD sequence {track} was found."));
    }
    let destination = tempfile::Builder::new()
        .prefix("coffee-vcd-")
        .suffix(".mpg")
        .tempfile()
        .map_err(|error| error.to_string())?
        .into_temp_path();
    fs::rename(source, &destination).map_err(|error| error.to_string())?;
    let file = fs::File::open(&destination).map_err(|error| error.to_string())?;
    Ok(tempfile::NamedTempFile::from_parts(file, destination))
}

fn optical_drive(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        path.starts_with("/dev")
            && path.metadata().is_ok_and(|meta| {
                meta.file_type().is_block_device() || meta.file_type().is_char_device()
            })
    }
    #[cfg(windows)]
    {
        let path = path.as_os_str().to_string_lossy();
        let path = path.trim_end_matches(['\\', '/']);
        matches!(path.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
    }
}
