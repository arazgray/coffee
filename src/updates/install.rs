use super::{Package, Result, Update};
#[cfg(windows)]
use std::path::PathBuf;
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

#[cfg(target_os = "linux")]
pub(super) fn detect(exe: &Path) -> Result<Package> {
    if !exe.starts_with("/usr/bin") {
        return Ok(Package::LinuxPortable);
    }
    if Command::new("/usr/bin/dpkg-query")
        .arg("-S")
        .arg(exe)
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.starts_with("coffee-media-player:"))
        })
    {
        return Ok(Package::Deb);
    }
    if Command::new("/usr/bin/rpm")
        .args(["-qf", "--qf", "%{NAME}"])
        .arg(exe)
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout == b"coffee-media-player")
    {
        return Ok(Package::Rpm);
    }
    Ok(Package::LinuxPortable)
}

#[cfg(target_os = "macos")]
pub(super) fn detect(exe: &Path) -> Result<Package> {
    mac_bundle(exe).map(|_| Package::MacApp)
}

#[cfg(windows)]
pub(super) fn detect(exe: &Path) -> Result<Package> {
    let dir = exe
        .parent()
        .ok_or("Couldn’t find the Windows installation.")?;
    let setup = dir.read_dir().is_ok_and(|entries| {
        entries.filter_map(|entry| entry.ok()).any(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name.strip_prefix("unins")
                    .and_then(|name| name.strip_suffix(".exe"))
                    .is_some_and(|id| id.len() == 3 && id.bytes().all(|c| c.is_ascii_digit()))
                    && entry.path().with_extension("dat").is_file()
            })
        })
    });
    Ok(if setup {
        Package::WindowsSetup
    } else {
        Package::WindowsPortable
    })
}

pub(super) fn apply(update: &Update, payload: &Path) -> Result<()> {
    // Check that the install type did not change while the update downloaded.
    if detect(&update.executable)? != update.package {
        return Err("Coffee’s installation changed. Reopen it and try the update again.".into());
    }
    match update.package {
        #[cfg(target_os = "linux")]
        Package::Deb | Package::Rpm => linux_managed(update, payload),
        #[cfg(target_os = "linux")]
        Package::LinuxPortable => linux_portable(payload, &update.executable),
        #[cfg(target_os = "macos")]
        Package::MacApp => mac_install(update, payload),
        #[cfg(windows)]
        Package::WindowsSetup => windows_setup(payload, &update.executable),
        #[cfg(windows)]
        Package::WindowsPortable => windows_portable(payload, &update.executable),
    }
}

fn checked_status(command: &mut Command, label: &str) -> Result<()> {
    let status = command
        .stdin(Stdio::null())
        .status()
        .map_err(|error| format!("{label}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} ({status})."))
    }
}

#[cfg(target_os = "linux")]
fn linux_managed(update: &Update, payload: &Path) -> Result<()> {
    let (mut inspect, manager, args): (Command, &str, &[&str]) = match update.package {
        Package::Deb => {
            let mut inspect = Command::new("/usr/bin/dpkg-deb");
            inspect.arg("-f").arg(payload).args(["Package", "Version"]);
            (inspect, "/usr/bin/apt-get", &["install", "-y"])
        }
        Package::Rpm => {
            let mut inspect = Command::new("/usr/bin/rpm");
            inspect
                .args(["-qp", "--qf", "Package: %{NAME}\nVersion: %{VERSION}\n"])
                .arg(payload);
            (inspect, "/usr/bin/dnf", &["install", "-y"])
        }
        _ => unreachable!(),
    };
    let expected = format!("Version: {}", update.version);
    let valid = inspect.output().is_ok_and(|output| {
        if !output.status.success() {
            return false;
        }
        let metadata = String::from_utf8_lossy(&output.stdout);
        metadata
            .lines()
            .any(|line| line == "Package: coffee-media-player")
            && metadata.lines().any(|line| line == expected)
    });
    if !valid {
        return Err(
            "The downloaded package does not identify itself as this version of Coffee.".into(),
        );
    }
    let mut install = privileged(manager)?;
    checked_status(
        install.args(args).arg(payload),
        "The system package manager couldn’t install Coffee",
    )
}

#[cfg(target_os = "linux")]
fn privileged(program: &str) -> Result<Command> {
    if unsafe { libc::geteuid() } == 0 {
        Ok(Command::new(program))
    } else if Path::new("/usr/bin/pkexec").is_file() {
        let mut command = Command::new("/usr/bin/pkexec");
        command.arg(program);
        Ok(command)
    } else {
        Err("Your installation needs administrator approval. Install policykit (pkexec), or update Coffee with your system package manager.".into())
    }
}

#[cfg(target_os = "linux")]
fn unpack_linux(payload: &Path, output: &mut fs::File) -> io::Result<()> {
    let expected = format!("coffee-linux-{}/bin/coffee", std::env::consts::ARCH);
    let decoder = flate2::read::GzDecoder::new(fs::File::open(payload)?);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() != Path::new(&expected) {
            continue;
        }
        if !entry.header().entry_type().is_file() || !(4..=64 * 1024 * 1024).contains(&entry.size())
        {
            break;
        }
        let mut magic = [0; 4];
        use io::{Read, Write};
        entry.read_exact(&mut magic)?;
        if &magic != b"\x7fELF" {
            break;
        }
        output.write_all(&magic)?;
        io::copy(&mut entry, output)?;
        output.sync_all()?;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "there is no Coffee executable in the archive",
    ))
}

#[cfg(target_os = "linux")]
fn linux_portable(payload: &Path, exe: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = exe
        .parent()
        .ok_or("Couldn’t find the Linux installation.")?;
    let output = tempfile::NamedTempFile::new_in(dir);
    let (mut staged, system_tar) = match output {
        Ok(staged) => (staged, false),
        // System-wide tar installs use the documented /usr/local prefix.
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && exe == Path::new("/usr/local/bin/coffee") =>
        {
            let file =
                tempfile::NamedTempFile::new_in(payload.parent().ok_or("No update folder.")?)
                    .map_err(|error| format!("Couldn’t stage Coffee: {error}"))?;
            (file, true)
        }
        Err(error) => return Err(format!("Couldn’t write to Coffee’s installation: {error}")),
    };
    unpack_linux(payload, staged.as_file_mut())
        .map_err(|error| format!("Couldn’t unpack Coffee: {error}"))?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("Couldn’t make Coffee executable: {error}"))?;
    if system_tar {
        // Copy to a sibling file and rename it into place only after copying
        // succeeds. The destination is fixed, not taken from release data.
        let shell = r#"set -eu
owner_dir=/usr/local/bin
new=$(/usr/bin/mktemp "$owner_dir/.coffee-update.XXXXXX")
trap '/usr/bin/rm -f -- "$new"' EXIT
/usr/bin/install -m 755 -- "$1" "$new"
/usr/bin/mv -fT -- "$new" "$owner_dir/coffee""#;
        let mut install = privileged("/bin/sh")?;
        checked_status(
            install
                .args(["-c", shell, "coffee-update"])
                .arg(staged.path()),
            "Couldn’t replace Coffee",
        )
    } else {
        // Close the writable descriptor before the executable becomes
        // visible at its installed path (otherwise exec can see ETXTBSY).
        staged
            .into_temp_path()
            .persist(exe)
            .map_err(|error| format!("Couldn’t replace Coffee: {}", error.error))?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn mac_bundle(exe: &Path) -> Result<&Path> {
    let bundle = exe
        .ancestors()
        .nth(3)
        .filter(|bundle| {
            bundle
                .extension()
                .is_some_and(|extension| extension == "app")
        })
        .filter(|bundle| bundle.join("Contents/MacOS/Coffee") == exe);
    bundle.ok_or_else(|| "Move Coffee.app to Applications before updating.".into())
}

#[cfg(target_os = "macos")]
fn plist_string(bundle: &Path, property: &str) -> Result<String> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", property, "raw", "-o", "-"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("The downloaded app is missing {property}."));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn mac_install(update: &Update, payload: &Path) -> Result<()> {
    let bundle = mac_bundle(&update.executable)?;
    // A cask owns the app in Applications. Let Homebrew update its receipt
    // and dependencies instead of silently replacing a managed app.
    if bundle == Path::new("/Applications/Coffee.app")
        && let Some(prefix) = ["/opt/homebrew", "/usr/local"]
            .into_iter()
            .map(Path::new)
            .find(|prefix| {
                prefix.join("Caskroom/coffee").is_dir() && prefix.join("bin/brew").is_file()
            })
    {
        let mut brew = Command::new(prefix.join("bin/brew"));
        brew.env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin:/usr/sbin:/sbin", prefix.display()),
        );
        return checked_status(
            brew.args(["upgrade", "--cask", "arazgray/tap/coffee"]),
            "Homebrew couldn’t upgrade Coffee",
        )
        .and_then(|()| {
            let version = plist_string(bundle, "CFBundleShortVersionString")?;
            if super::Version::parse(&version).is_some_and(|version| version >= update.version) {
                Ok(())
            } else {
                Err(
                    "Homebrew does not have the new cask yet. Run brew update, then try again."
                        .into(),
                )
            }
        });
    }
    let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
    checked_status(
        Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(payload)
            .arg(scratch.path()),
        "Couldn’t unpack Coffee.app",
    )?;
    let candidate = scratch.path().join("Coffee.app");
    if plist_string(&candidate, "CFBundleIdentifier")? != "com.arazgray.coffee"
        || plist_string(&candidate, "CFBundleShortVersionString")? != update.version.to_string()
        || !candidate.join("Contents/MacOS/Coffee").is_file()
    {
        return Err(
            "The downloaded app does not identify itself as this version of Coffee.".into(),
        );
    }
    checked_status(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(&candidate),
        "The downloaded Coffee.app failed its code signature check",
    )?;
    let parent = bundle.parent().ok_or("Couldn’t find Applications.")?;
    let staging = match tempfile::Builder::new()
        .prefix(".coffee-update-")
        .tempdir_in(parent)
    {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return mac_authorize(&candidate, bundle);
        }
        Err(error) => return Err(format!("Couldn’t stage Coffee.app: {error}")),
    };
    let new = staging.path().join("Coffee.app");
    let backup = staging.path().join("Previous.app");
    checked_status(
        Command::new("/usr/bin/ditto").arg(&candidate).arg(&new),
        "Couldn’t prepare the replacement app",
    )?;
    if let Err(error) = fs::rename(bundle, &backup) {
        if error.kind() == io::ErrorKind::PermissionDenied {
            return mac_authorize(&candidate, bundle);
        }
        return Err(format!("Couldn’t move the previous app: {error}"));
    }
    if let Err(error) = fs::rename(&new, bundle) {
        if fs::rename(&backup, bundle).is_err() {
            let backup_dir = staging.keep();
            return Err(format!(
                "Couldn’t replace Coffee. The previous app is in {}.",
                backup_dir.display()
            ));
        }
        return Err(format!("Couldn’t replace Coffee: {error}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn mac_authorize(candidate: &Path, bundle: &Path) -> Result<()> {
    use std::io::Write;
    // The two paths are arguments to osascript, not interpolated into the
    // script. AppleScript quotes them before handing them to the shell.
    let script = r#"
on run argv
    set src to quoted form of (item 1 of argv)
    set appPath to quoted form of (item 2 of argv)
    do shell script ("set -eu; src=" & src & "; app=" & appPath & "; parent=${app%/*}; stage=$(/usr/bin/mktemp -d \"$parent/.coffee-update.XXXXXX\"); /usr/bin/ditto \"$src\" \"$stage/Coffee.app\"; /bin/mv \"$app\" \"$stage/Previous.app\"; if /bin/mv \"$stage/Coffee.app\" \"$app\"; then /bin/rm -rf \"$stage\"; else /bin/mv \"$stage/Previous.app\" \"$app\"; exit 1; fi") with administrator privileges
end run
"#;
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-")
        .arg(candidate)
        .arg(bundle)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    child
        .stdin
        .take()
        .ok_or("Couldn’t request macOS authorization.")?
        .write_all(script.as_bytes())
        .map_err(|error| error.to_string())?;
    let status = child.wait().map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("macOS did not authorize the app replacement.".into())
    }
}

#[cfg(windows)]
fn windows_setup(payload: &Path, exe: &Path) -> Result<()> {
    let install_dir = exe
        .parent()
        .ok_or("Couldn’t find the installation folder.")?;
    let mut target = std::ffi::OsString::from("/DIR=");
    target.push(install_dir);
    checked_status(
        Command::new(payload)
            .args(["/SILENT", "/NORESTART", "/NORESTARTAPPLICATIONS"])
            .arg(target),
        "The Coffee installer did not finish",
    )
}

#[cfg(windows)]
fn windows_portable(payload: &Path, exe: &Path) -> Result<()> {
    if !exe
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("Coffee.exe"))
    {
        return Err("Rename the portable executable to Coffee.exe before updating.".into());
    }
    let dir = exe.parent().ok_or("Couldn’t find the portable folder.")?;
    let stage = tempfile::Builder::new()
        .prefix(".coffee-update-")
        .tempdir_in(dir)
        .map_err(|error| format!("Couldn’t write to the portable folder: {error}"))?;
    let files = unpack_windows(payload, stage.path())
        .map_err(|error| format!("Couldn’t unpack the portable update: {error}"))?;
    swap_windows(dir, stage, files).map_err(|error| {
        format!("{error}. Close all other Coffee windows before trying a portable update again.")
    })
}

#[cfg(windows)]
fn unpack_windows(payload: &Path, stage: &Path) -> io::Result<Vec<PathBuf>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(payload)?)?;
    let mut total = 0u64;
    let mut files = Vec::new();
    let mut names = std::collections::HashSet::new();
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected portable update contents",
        )
    };
    if archive.len() > 10_000 {
        return Err(invalid());
    }
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let path = entry.enclosed_name().ok_or_else(invalid)?;
        let mut components = path.components();
        let top = components
            .next()
            .ok_or_else(invalid)?
            .as_os_str()
            .to_string_lossy();
        if path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(invalid());
        }
        if top != "licenses"
            && (components.next().is_some()
                || !(top == "Coffee.exe"
                    || top == "ffmpeg.exe"
                    || top.ends_with(".dll")
                    || matches!(
                        &*top,
                        "README.md" | "LICENSE" | "LUCIDE-LICENSE" | "WINDOWS-RUNTIME.txt"
                    )))
        {
            return Err(invalid());
        }
        // Reject Windows device/alternate-stream syntax and ambiguous names.
        if path.components().any(|component| {
            let name = component.as_os_str().to_string_lossy();
            name.contains([':', '\\']) || name.ends_with([' ', '.'])
        }) {
            return Err(invalid());
        }
        if entry.is_dir() {
            continue;
        }
        if !entry.is_file()
            || entry.is_symlink()
            || !names.insert(path.to_string_lossy().to_ascii_lowercase())
        {
            return Err(invalid());
        }
        total = total.checked_add(entry.size()).ok_or_else(invalid)?;
        if total > 1024 * 1024 * 1024 {
            return Err(invalid());
        }
        let out = stage.join("new").join(&path);
        fs::create_dir_all(out.parent().ok_or_else(invalid)?)?;
        io::copy(&mut entry, &mut fs::File::create_new(&out)?)?;
        files.push(path);
    }
    if !names.contains("coffee.exe") || !names.contains("libmpv-2.dll") {
        return Err(invalid());
    }
    // Swap the executable last, after the rest of its runtime is ready.
    files.sort_by_key(|path| path == Path::new("Coffee.exe"));
    Ok(files)
}

#[cfg(windows)]
fn safe_windows_destination(dir: &Path, relative: &Path) -> io::Result<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let mut out = dir.to_owned();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        out.push(part);
        match fs::symlink_metadata(&out) {
            Ok(meta)
                if meta.file_attributes() & 0x400 != 0
                    || (parts.peek().is_some() && !meta.is_dir())
                    || (parts.peek().is_none() && !meta.is_file()) =>
            {
                return Err(io::Error::other(
                    "The portable update would overwrite a link or unexpected directory",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && parts.peek().is_some() => {
                fs::create_dir(&out)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(out)
}

#[cfg(windows)]
fn swap_windows(dir: &Path, stage: tempfile::TempDir, files: Vec<PathBuf>) -> io::Result<()> {
    let mut moved = Vec::new();
    let result = (|| {
        let backup = stage.path().join("old");
        fs::create_dir(&backup)?;
        for (index, relative) in files.iter().enumerate() {
            let out = safe_windows_destination(dir, relative)?;
            let old = if out.exists() {
                let path = backup.join(index.to_string());
                fs::rename(&out, &path)?;
                Some(path)
            } else {
                None
            };
            moved.push((out.clone(), old));
            fs::rename(stage.path().join("new").join(relative), &out)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let mut restored = true;
        for (out, old) in moved.into_iter().rev() {
            if out.exists() && fs::remove_file(&out).is_err() {
                restored = false;
            }
            if let Some(old) = old
                && fs::rename(old, out).is_err()
            {
                restored = false;
            }
        }
        if !restored {
            return Err(io::Error::other(format!(
                "The previous files are in {}",
                stage.keep().display()
            )));
        }
    }
    result
}

pub(super) fn restart(exe: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-n").arg(mac_bundle(exe)?);
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(exe);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Couldn’t reopen Coffee: {error}"))?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn wait_for_exit(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|&pid| pid > 1)
        .ok_or("Invalid player process.")?;
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < until {
        // Signal 0 only checks that this process identifier still exists.
        if unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Coffee is still running. Quit it, reopen it, and try again.".into())
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn archive(path: &Path, entry: &str, bytes: &[u8]) {
        let compressed = flate2::write::GzEncoder::new(
            fs::File::create(path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(compressed);
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, entry, bytes).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn portable_update_only_swaps_coffee_after_a_valid_executable_is_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("coffee");
        let payload = dir.path().join("package.tar.gz");
        let entry = format!("coffee-linux-{}/bin/coffee", std::env::consts::ARCH);
        fs::write(&exe, b"old").unwrap();
        fs::write(dir.path().join("other.txt"), b"unrelated").unwrap();
        archive(&payload, &entry, b"not executable");
        assert!(linux_portable(&payload, &exe).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        archive(&payload, &entry, b"\x7fELFreplacement");
        linux_portable(&payload, &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"\x7fELFreplacement");
        assert_eq!(
            fs::metadata(exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::read(dir.path().join("other.txt")).unwrap(),
            b"unrelated"
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use io::Write;

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for &(name, bytes) in files {
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn portable_update_rejects_unexpected_entries_and_keeps_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Coffee.exe");
        let zip = dir.path().join("package.zip");
        let dll = dir.path().join("libmpv-2.dll");
        fs::write(&exe, b"old executable").unwrap();
        fs::write(&dll, b"old runtime").unwrap();
        fs::write(dir.path().join("notes.txt"), b"unrelated").unwrap();
        make_zip(
            &zip,
            &[
                ("Coffee.exe", b"new"),
                ("libmpv-2.dll", b"runtime"),
                ("outside/other.exe", b"unexpected"),
            ],
        );
        assert!(windows_portable(&zip, &exe).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old executable");
        make_zip(
            &zip,
            &[
                ("Coffee.exe", b"new"),
                ("libmpv-2.dll", b"runtime"),
                ("licenses/package/LICENSE", b"license"),
            ],
        );
        windows_portable(&zip, &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(fs::read(&dll).unwrap(), b"runtime");
        assert_eq!(
            fs::read(dir.path().join("notes.txt")).unwrap(),
            b"unrelated"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;

    fn bundle(path: &Path, version: &str) {
        let contents = path.join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::copy("/bin/echo", contents.join("MacOS/Coffee")).unwrap();
        fs::write(
            contents.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.arazgray.coffee</string>
<key>CFBundleExecutable</key><string>Coffee</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn standalone_app_replacement_checks_identity_and_keeps_the_parent_folder() {
        let temp = tempfile::tempdir().unwrap();
        let installed = temp.path().join("Applications");
        let current = installed.join("Coffee.app");
        bundle(&current, "1.13.0");
        fs::write(installed.join("Other.txt"), b"keep").unwrap();
        let staging = temp.path().join("source/Coffee.app");
        bundle(&staging, "1.14.0");
        checked_status(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(&staging),
            "Couldn’t sign the test app",
        )
        .unwrap();
        let payload = temp.path().join("package.zip");
        checked_status(
            Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(&staging)
                .arg(&payload),
            "Couldn’t package the test app",
        )
        .unwrap();
        let update = Update {
            tag: "v1.14".into(),
            version: super::super::Version::parse("1.14.0").unwrap(),
            package: Package::MacApp,
            executable: current.join("Contents/MacOS/Coffee"),
            asset: super::super::Asset {
                name: String::new(),
                size: 0,
                digest: None,
            },
        };
        mac_install(&update, &payload).unwrap();
        assert_eq!(
            plist_string(&current, "CFBundleShortVersionString").unwrap(),
            "1.14.0"
        );
        assert_eq!(fs::read(installed.join("Other.txt")).unwrap(), b"keep");
    }
}

#[cfg(windows)]
pub(super) fn wait_for_exit(pid: u32) -> Result<()> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    if pid == 0 {
        return Err("Invalid player process.".into());
    }
    let handle = unsafe { OpenProcess(0x00100000, 0, pid) }; // SYNCHRONIZE
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(87) {
            Ok(())
        } else {
            Err(error.to_string())
        };
    }
    let status = unsafe { WaitForSingleObject(handle, Duration::from_secs(30).as_millis() as u32) };
    unsafe { CloseHandle(handle) };
    if status == 0 {
        Ok(())
    } else {
        Err("Coffee is still running. Close it and try again.".into())
    }
}
