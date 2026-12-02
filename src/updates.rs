//! User-initiated updates from the official GitHub release. The checker never
//! downloads or launches an installer until the user clicks Update.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fmt,
    fs::{self, File},
    io::{self, Read, Write},
    path::PathBuf,
    process::{self, Command, Stdio},
    time::Duration,
};
use url::Url;

const REPO: &str = "arazgray/coffee";
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;
const MAX_METADATA: u64 = 512 * 1024;
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub const RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
const UPDATE_MARKER: &[u8] = b"Coffee update staging\n";

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Version([u32; 3]);

impl Version {
    fn parse(input: &str) -> Option<Self> {
        let mut version = [0; 3];
        let parts: Vec<_> = input.split('.').collect();
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty()
                || (part.len() > 1 && part.starts_with('0'))
                || !part.bytes().all(|ch| ch.is_ascii_digit())
            {
                return None;
            }
            version[i] = part.parse().ok()?;
        }
        Some(Self(version))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Package {
    #[cfg(target_os = "linux")]
    Deb,
    #[cfg(target_os = "linux")]
    Rpm,
    #[cfg(target_os = "linux")]
    LinuxPortable,
    #[cfg(target_os = "macos")]
    MacApp,
    #[cfg(windows)]
    WindowsSetup,
    #[cfg(windows)]
    WindowsPortable,
}

impl Package {
    fn asset_name(self, version: Version, arch: &str) -> Option<String> {
        match (self, arch) {
            #[cfg(target_os = "linux")]
            (Self::Deb, "x86_64") => Some(format!("coffee-{version}-amd64.deb")),
            #[cfg(target_os = "linux")]
            (Self::Deb, "aarch64") => Some(format!("coffee-{version}-arm64.deb")),
            #[cfg(target_os = "linux")]
            (Self::Rpm, "x86_64" | "aarch64") => {
                Some(format!("coffee-media-player-{version}-1.{arch}.rpm"))
            }
            #[cfg(target_os = "linux")]
            (Self::LinuxPortable, "x86_64" | "aarch64") => {
                Some(format!("coffee-{version}-linux-{arch}.tar.gz"))
            }
            #[cfg(target_os = "macos")]
            (Self::MacApp, "x86_64") => Some(format!("coffee-{version}-macos-x86_64.zip")),
            #[cfg(target_os = "macos")]
            (Self::MacApp, "aarch64") => Some(format!("coffee-{version}-macos-arm64.zip")),
            #[cfg(windows)]
            (Self::WindowsSetup, "x86_64") => {
                Some(format!("coffee-{version}-windows-x86_64-setup.exe"))
            }
            #[cfg(windows)]
            (Self::WindowsPortable, "x86_64") => {
                Some(format!("coffee-{version}-windows-x86_64.zip"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Asset {
    name: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

impl Asset {
    fn checksum(&self) -> Option<&str> {
        self.digest
            .as_deref()?
            .strip_prefix("sha256:")
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
    }

    fn verify(&self, hash: Sha256, size: u64) -> Result<()> {
        if self.size != size {
            return Err("The update download is incomplete. Please try again.".into());
        }
        if !self.checksum().is_some_and(|expected| {
            expected.eq_ignore_ascii_case(&format!("{:x}", hash.finalize()))
        }) {
            return Err("The update checksum did not match. Nothing was installed.".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Update {
    tag: String,
    version: Version,
    package: Package,
    executable: PathBuf,
    asset: Asset,
}

impl Update {
    pub fn version(&self) -> String {
        self.version.to_string()
    }

    fn valid(&self) -> bool {
        self.tag.strip_prefix('v').and_then(Version::parse) == Some(self.version)
            && self
                .package
                .asset_name(self.version, env::consts::ARCH)
                .is_some_and(|name| name == self.asset.name)
            && (1..=MAX_PACKAGE).contains(&self.asset.size)
            && self.asset.checksum().is_some()
            && self.executable.is_absolute()
    }
}

fn select(
    metadata: Metadata,
    current: Version,
    package: Package,
    executable: PathBuf,
) -> Option<Update> {
    let version = Version::parse(metadata.tag_name.strip_prefix('v')?)?;
    if metadata.draft || metadata.prerelease || version <= current {
        return None;
    }
    let name = package.asset_name(version, env::consts::ARCH)?;
    let asset = metadata
        .assets
        .into_iter()
        .find(|asset| asset.name == name)?;
    let update = Update {
        tag: metadata.tag_name,
        version,
        package,
        executable,
        asset,
    };
    update.valid().then_some(update)
}

fn current_version() -> Version {
    #[cfg(not(debug_assertions))]
    return Version::parse(env!("CARGO_PKG_VERSION")).expect("version in Cargo.toml");
    #[cfg(debug_assertions)]
    env::var("COFFEE_TEST_UPDATE_CURRENT")
        .ok()
        .as_deref()
        .and_then(Version::parse)
        .unwrap_or_else(|| {
            Version::parse(env!("CARGO_PKG_VERSION")).expect("version in Cargo.toml")
        })
}

fn release_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "api.github.com"
                    | "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

fn request(url: &str, timeout: Duration) -> Result<ureq::http::Response<ureq::Body>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_recv_body(Some(timeout))
        .timeout_global(Some(timeout))
        .build()
        .into();
    let mut url = Url::parse(url).map_err(|_| "Invalid update address.")?;
    for _ in 0..6 {
        if !release_url(&url) {
            return Err("GitHub redirected the update to an unexpected address.".into());
        }
        let response = agent
            .get(url.as_str())
            .header("User-Agent", concat!("Coffee/", env!("CARGO_PKG_VERSION")))
            .call()
            .map_err(|_| "Couldn’t reach GitHub to download the update.")?;
        if response.status().is_success() {
            return Ok(response);
        }
        if !response.status().is_redirection() {
            return Err(format!(
                "GitHub returned HTTP {}.",
                response.status().as_u16()
            ));
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|header| header.to_str().ok())
            .ok_or("The update download redirect was incomplete.")?;
        url = url.join(location).map_err(|_| "Invalid update redirect.")?;
    }
    Err("Too many redirects while downloading the update.".into())
}

pub fn check() -> Result<Option<Update>> {
    sweep_old_updates();
    let executable = env::current_exe()
        .map_err(|error| format!("Couldn’t find Coffee’s installation: {error}"))?;
    // Windows canonical paths use a verbatim prefix that installer command
    // line parsers do not consistently accept.
    #[cfg(not(windows))]
    let executable = executable
        .canonicalize()
        .map_err(|error| format!("Couldn’t find Coffee’s installation: {error}"))?;
    let package = install::detect(&executable)?;
    let response = request(
        &format!("https://api.github.com/repos/{REPO}/releases/latest"),
        Duration::from_secs(18),
    )?;
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Couldn’t read the release information.")?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("The release information was larger than expected.".into());
    }
    let metadata = serde_json::from_slice(&bytes).map_err(|_| "Invalid release information.")?;
    Ok(select(metadata, current_version(), package, executable))
}

fn sweep_old_updates() {
    let Ok(entries) = fs::read_dir(env::temp_dir()) else {
        return;
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("coffee-update-"))
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let marker = entry.path().join(".coffee-update");
        if !fs::symlink_metadata(&marker).is_ok_and(|meta| {
            let valid = meta.is_file()
                && meta.len() == UPDATE_MARKER.len() as u64
                && meta
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(2 * 24 * 60 * 60));
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                valid && meta.uid() == unsafe { libc::geteuid() }
            }
            #[cfg(windows)]
            valid
        }) || !fs::read(&marker).is_ok_and(|marker| marker == UPDATE_MARKER)
        {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn verified_copy(
    asset: &Asset,
    mut source: impl Read,
    mut out: impl Write,
    mut progress: impl FnMut(u8),
) -> Result<()> {
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut percent = 0;
    let mut bytes = [0; 64 * 1024];
    loop {
        let read = source
            .read(&mut bytes)
            .map_err(|_| "The update download was interrupted.")?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > asset.size || size > MAX_PACKAGE {
            return Err("The update was larger than expected.".into());
        }
        hash.update(&bytes[..read]);
        out.write_all(&bytes[..read])
            .map_err(|error| format!("Couldn’t save the update: {error}"))?;
        let new_percent = (size * 100 / asset.size).min(99) as u8;
        if new_percent != percent {
            percent = new_percent;
            progress(percent);
        }
    }
    asset.verify(hash, size)?;
    out.flush()
        .map_err(|error| format!("Couldn’t save the update: {error}"))?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Job {
    update: Update,
    parent: u32,
}

pub struct Prepared(tempfile::TempDir);

pub fn prepare(update: Update, progress: impl FnMut(u8)) -> Result<Prepared> {
    if !update.valid() || update.version <= current_version() {
        return Err("No newer verified update is available.".into());
    }
    let dir = tempfile::Builder::new()
        .prefix("coffee-update-")
        .tempdir()
        .map_err(|error| format!("Couldn’t create a temporary update folder: {error}"))?;
    fs::write(dir.path().join(".coffee-update"), UPDATE_MARKER)
        .map_err(|error| format!("Couldn’t initialize the temporary update folder: {error}"))?;
    let url = format!(
        "https://github.com/{REPO}/releases/download/{}/{}",
        update.tag, update.asset.name
    );
    let response = request(&url, Duration::from_secs(15 * 60))?;
    let file = File::create_new(dir.path().join(&update.asset.name))
        .map_err(|error| format!("Couldn’t save the update: {error}"))?;
    verified_copy(
        &update.asset,
        response.into_body().into_reader(),
        file,
        progress,
    )?;
    fs::copy(&update.executable, dir.path().join(helper_name()))
        .map_err(|error| format!("Couldn’t stage the update helper: {error}"))?;
    let job = Job {
        update,
        parent: process::id(),
    };
    let file = File::create_new(dir.path().join("job.json"))
        .map_err(|error| format!("Couldn’t save the update instructions: {error}"))?;
    serde_json::to_writer(file, &job)
        .map_err(|error| format!("Couldn’t save the update instructions: {error}"))?;
    Ok(Prepared(dir))
}

fn helper_name() -> &'static str {
    if cfg!(windows) {
        "coffee-update.exe"
    } else {
        "coffee-update"
    }
}

impl Prepared {
    pub fn hand_off(self) -> Result<()> {
        let dir = self.0;
        Command::new(dir.path().join(helper_name()))
            .arg("--apply-coffee-update")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|error| format!("Couldn’t launch the update helper: {error}"))?;
        // The helper reads this directory after the running player exits.
        let _ = dir.keep();
        Ok(())
    }
}

pub fn run_helper() -> Result<()> {
    let helper = env::current_exe().map_err(|error| error.to_string())?;
    let dir = helper.parent().ok_or("No update folder.")?;
    if helper.file_name().and_then(|name| name.to_str()) != Some(helper_name())
        || !dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("coffee-update-"))
    {
        return Err("Run the update from inside Coffee.".into());
    }
    let file = File::open(dir.join("job.json")).map_err(|error| error.to_string())?;
    let job: Job =
        serde_json::from_reader(file.take(MAX_METADATA)).map_err(|error| error.to_string())?;
    if !job.update.valid() || job.update.version <= current_version() || job.parent == process::id()
    {
        return Err("No newer verified update is available.".into());
    }
    install::wait_for_exit(job.parent)?;
    let payload = dir.join(&job.update.asset.name);
    let result = (|| {
        let file = File::open(&payload).map_err(|error| error.to_string())?;
        verified_copy(&job.update.asset, file, io::sink(), |_| {})?;
        install::apply(&job.update, &payload)
    })();
    if let Err(error) = &result {
        eprintln!("Coffee update: {error}");
        crate::platform::error_dialog(&format!("Coffee wasn’t updated.\n\n{error}"));
    }
    let _ = fs::remove_file(&payload);
    let _ = fs::remove_file(dir.join("job.json"));
    let restart = install::restart(&job.update.executable);
    // Unix can unlink the running helper; Windows leaves the small helper in
    // the user’s temporary directory for the OS to clean up.
    if fs::remove_file(&helper).is_ok() {
        let _ = fs::remove_file(dir.join(".coffee-update"));
        let _ = fs::remove_dir(dir);
    }
    restart
}

mod install;

#[cfg(test)]
mod tests {
    use super::*;

    fn platform_test_package() -> Package {
        #[cfg(target_os = "linux")]
        return Package::LinuxPortable;
        #[cfg(target_os = "macos")]
        return Package::MacApp;
        #[cfg(windows)]
        return Package::WindowsSetup;
    }

    fn asset_for(bytes: &[u8]) -> Asset {
        Asset {
            name: platform_test_package()
                .asset_name(Version([1, 14, 0]), env::consts::ARCH)
                .unwrap(),
            size: bytes.len() as u64,
            digest: Some(format!("sha256:{:x}", Sha256::digest(bytes))),
        }
    }

    fn metadata() -> Metadata {
        Metadata {
            tag_name: "v1.14".into(),
            draft: false,
            prerelease: false,
            assets: vec![asset_for(b"test")],
        }
    }

    #[test]
    fn accepts_only_a_newer_stable_release_with_the_exact_platform_asset() {
        let exe = tempfile::tempdir().unwrap().path().join("Coffee");
        let pick = |metadata, current| {
            select(
                metadata,
                Version::parse(current).unwrap(),
                platform_test_package(),
                exe.clone(),
            )
        };
        assert_eq!(pick(metadata(), "1.9.0").unwrap().version(), "1.14.0");
        assert!(pick(metadata(), "1.14.0").is_none());
        assert!(pick(metadata(), "1.15.0").is_none());
        for tag in [
            "v1.014",
            "v1.14-rc1",
            "v1.14.0/../../",
            "v1.14.٠",
            "v1.14.0.1",
        ] {
            assert!(
                pick(
                    Metadata {
                        tag_name: tag.to_owned(),
                        ..metadata()
                    },
                    "1.13.0"
                )
                .is_none()
            );
        }
        assert!(
            pick(
                Metadata {
                    prerelease: true,
                    ..metadata()
                },
                "1.13.0"
            )
            .is_none()
        );
        assert!(
            pick(
                Metadata {
                    draft: true,
                    ..metadata()
                },
                "1.13.0"
            )
            .is_none()
        );
        let mut wrong = metadata();
        wrong.assets[0].name = "Coffee.zip".into();
        assert!(pick(wrong, "1.13.0").is_none());
        let mut unverified = metadata();
        unverified.assets[0].digest = None;
        assert!(pick(unverified, "1.13.0").is_none());
    }

    #[test]
    fn refuses_untrusted_or_insecure_redirects() {
        for url in [
            "https://github.com/arazgray/coffee/releases/latest",
            "https://release-assets.githubusercontent.com/github-production-release-asset/x",
        ] {
            assert!(release_url(&Url::parse(url).unwrap()));
        }
        for url in [
            "http://github.com/",
            "https://github.com:9443/",
            "https://github.com.attacker.invalid/",
            "https://github.com@attacker.invalid/",
            "https://alice@github.com/",
            "file:///tmp/coffee.zip",
        ] {
            assert!(!release_url(&Url::parse(url).unwrap()));
        }
    }

    #[test]
    fn corrupt_truncated_or_oversized_downloads_are_refused() {
        let asset = asset_for(b"verified");
        let mut out = Vec::new();
        verified_copy(&asset, &b"verified"[..], &mut out, |_| {}).unwrap();
        assert_eq!(out, b"verified");
        for bytes in [&b"corrupt!"[..], &b"truncated"[..5], &b"verified+"[..]] {
            assert!(verified_copy(&asset, bytes, io::sink(), |_| {}).is_err());
        }
    }
}
