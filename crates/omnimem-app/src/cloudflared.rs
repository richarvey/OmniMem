//! Running Cloudflare's `cloudflared` for the tunnel OmniMem Cloud offers
//! (`crate::cloud_tunnel`): finding it, fetching a pinned release when there
//! is none, the command line, and a supervisor that keeps it running while
//! the tunnel is wanted and takes it away with OmniMem.
//!
//! The invocation, for a tunnel OmniMem Cloud creates locally managed
//! (`config_src: "local"`, so the ingress is ours, not Cloudflare's):
//!
//! ```text
//! TUNNEL_TOKEN=<token> cloudflared tunnel --config <data>/cloud/cloudflared.yml
//!     --no-autoupdate --output json --loglevel info --grace-period 5s
//!     run --url http://127.0.0.1:<port>
//! ```
//!
//! `--url` belongs to `run`, the rest to `tunnel` (`cloudflared tunnel run
//! --help` lists them so). The token is in the environment, which `ps`
//! doesn't show, never an argument. `--config` names a file of OmniMem's
//! own, so an `/etc/cloudflared/config.yml` or `~/.cloudflared/config.yml`
//! with ingress rules of somebody else's is never read. `--loglevel info`
//! because debug logs every request's headers, tokens among them, and any
//! `TUNNEL_*` setting in OmniMem's environment is kept from the child for
//! the same reason. JSON lines are what the supervisor reads its state from.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use tokio::io::AsyncBufReadExt;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

/// `CLOUDFLARED_PATH`: the `cloudflared` to run, ahead of the PATH and the
/// download.
pub const CLOUDFLARED_PATH: &str = "CLOUDFLARED_PATH";

// The pinned release. To move to a newer one: pick it on
// github.com/cloudflare/cloudflared/releases, set VERSION, and give each
// asset below the SHA-256 GitHub lists beside it (`sha256`). For the macOS
// archives, `binary_sha256` is the SHA-256 of the `cloudflared` inside
// (`tar xzf` it, then `shasum -a 256`); for a bare binary it is the same as
// `sha256`. The Docker image pins the same version and Linux hashes in
// packaging/docker/Dockerfile, and a test fails until both agree.

/// The `cloudflared` release OmniMem downloads.
pub const VERSION: &str = "2026.12.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packed {
    /// The binary itself.
    Bare,
    /// A gzipped tar holding `cloudflared` (the macOS releases).
    Tgz,
}

#[derive(Debug, Clone, Copy)]
struct Asset {
    os: &'static str,
    arch: &'static str,
    file: &'static str,
    packed: Packed,
    sha256: &'static str,
    binary_sha256: &'static str,
}

const ASSETS: [Asset; 5] = [
    Asset {
        os: "linux",
        arch: "x86_64",
        file: "cloudflared-linux-amd64",
        packed: Packed::Bare,
        sha256: "55a73f40dfac9bee4a3bde83d8e8ff9364ba35816c4921adca949dc4fb9ba3ef",
        binary_sha256: "55a73f40dfac9bee4a3bde83d8e8ff9364ba35816c4921adca949dc4fb9ba3ef",
    },
    Asset {
        os: "linux",
        arch: "aarch64",
        file: "cloudflared-linux-arm64",
        packed: Packed::Bare,
        sha256: "113022beb797eb4bb1fa4a32f451aac7ea013dbfad1a55ee22b59c424bf2d373",
        binary_sha256: "113022beb797eb4bb1fa4a32f451aac7ea013dbfad1a55ee22b59c424bf2d373",
    },
    Asset {
        os: "macos",
        arch: "x86_64",
        file: "cloudflared-darwin-amd64.tgz",
        packed: Packed::Tgz,
        sha256: "09d1bf18ac1659e14d008e4111be2e312b0227173ace39f96219c8e1fa3bf5a7",
        binary_sha256: "0a36e20797f48bf8db09baa95a99a5f1293ebdc027b46ad9bc82b3166e0d791b",
    },
    Asset {
        os: "macos",
        arch: "aarch64",
        file: "cloudflared-darwin-arm64.tgz",
        packed: Packed::Tgz,
        sha256: "898c3fbb9660b56c1badc03e9cb978e9c503c206dc9ce611126da681de726d60",
        binary_sha256: "95b34a85e06aa1d11e3b62fc305fa41078f33db0774f9c6ef5a298f52b1ba9dc",
    },
    Asset {
        os: "windows",
        arch: "x86_64",
        file: "cloudflared-windows-amd64.exe",
        packed: Packed::Bare,
        sha256: "d0e5ea55d46d0d28e5b55029f5a960b08751594634eb75e43652aeeb0082bcba",
        binary_sha256: "d0e5ea55d46d0d28e5b55029f5a960b08751594634eb75e43652aeeb0082bcba",
    },
];

/// The largest download taken: the releases are 20 to 60 MB.
const MOST_BYTES: u64 = 128 * 1024 * 1024;

fn asset_for(os: &str, arch: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.os == os && a.arch == arch)
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

/// Where a `cloudflared` came from, for the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `CLOUDFLARED_PATH`
    Setting,
    /// The PATH, or one of the usual bin folders.
    Path,
    /// Fetched by OmniMem into its data folder.
    Downloaded,
}

/// A `cloudflared` to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub program: PathBuf,
    pub source: Source,
}

impl Found {
    /// What the panel says of it.
    pub fn describe(&self) -> String {
        let from = match self.source {
            Source::Setting => "CLOUDFLARED_PATH",
            Source::Path => "found on this machine",
            Source::Downloaded => "downloaded by OmniMem",
        };
        format!("{} ({from})", self.program.display())
    }
}

/// The folders searched for `cloudflared`: the PATH, then the usual bin
/// folders, since an app started from Finder or a service manager has a
/// short PATH.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join(".local/bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    #[cfg(windows)]
    if let Some(files) = std::env::var_os("ProgramFiles") {
        dirs.push(PathBuf::from(files).join("cloudflared"));
    }
    dirs
}

fn on_path() -> Option<PathBuf> {
    search_dirs()
        .into_iter()
        .map(|dir| dir.join(exe_name()))
        .find(|candidate| candidate.is_file())
}

/// Where the download goes: a folder for each version, so moving the pin
/// fetches the new one and leaves nothing to mix up.
pub fn downloaded_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloudflared").join(VERSION).join(exe_name())
}

/// Whether this runs inside the Flatpak, whose sandbox has its own `/usr`
/// and none of the machine's programs. Flatpak sets `FLATPAK_ID`; it isn't a
/// setting, so it is read from the process, as `daydream::refuse_in_flatpak`
/// reads it.
fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some_and(|id| !id.is_empty())
}

/// The `cloudflared` to run: `CLOUDFLARED_PATH`, else one on this machine,
/// else the pinned release, downloaded and checked the first time it is
/// wanted. Blocking: it may download.
pub fn find(data_dir: &Path) -> Result<Found> {
    if let Some(set) = omnimem_core::env::var(CLOUDFLARED_PATH)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        let program = PathBuf::from(&set);
        if !program.is_file() {
            if in_flatpak() {
                bail!(
                    "CLOUDFLARED_PATH is {set}, which the Flatpak's sandbox can't see: leave CLOUDFLARED_PATH empty and OmniMem downloads cloudflared itself"
                );
            }
            bail!("CLOUDFLARED_PATH is {set}, which isn't a file");
        }
        return Ok(Found {
            program,
            source: Source::Setting,
        });
    }
    if let Some(program) = on_path() {
        return Ok(Found {
            program,
            source: Source::Path,
        });
    }
    let asset = asset_for(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        anyhow!(
            "cloudflared has no release for {} on {} to download: install it and set {CLOUDFLARED_PATH}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let program = install(&downloaded_path(data_dir), asset, fetch)?;
    Ok(Found {
        program,
        source: Source::Downloaded,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn release_url(asset: &Asset) -> String {
    format!(
        "https://github.com/cloudflare/cloudflared/releases/download/{VERSION}/{}",
        asset.file
    )
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_mins(10))
        .user_agent(concat!("omnimem/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let response = client.get(url).send()?.error_for_status()?;
    let mut bytes = Vec::new();
    response
        .take(MOST_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("downloading cloudflared")?;
    if bytes.len() as u64 > MOST_BYTES {
        bail!("{url} is far larger than a cloudflared release");
    }
    Ok(bytes)
}

/// Put the asset's binary at `path`, unless the one there already is it.
/// Nothing is written that doesn't match the pinned hashes.
fn install(
    path: &Path,
    asset: &Asset,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    if std::fs::read(path).is_ok_and(|bytes| sha256_hex(&bytes) == asset.binary_sha256) {
        return Ok(path.to_path_buf());
    }
    let url = release_url(asset);
    info!(url = %url, "downloading cloudflared {VERSION} for OmniMem Cloud's tunnel");
    let fetched = fetch(&url)?;
    if sha256_hex(&fetched) != asset.sha256 {
        bail!("the cloudflared downloaded from {url} isn't the release OmniMem pins");
    }
    let binary = match asset.packed {
        Packed::Bare => fetched,
        Packed::Tgz => {
            use std::io::Read;
            let mut tar = Vec::new();
            flate2::read::GzDecoder::new(fetched.as_slice())
                .take(MOST_BYTES + 1)
                .read_to_end(&mut tar)
                .context("unpacking cloudflared")?;
            untar_one(&tar, "cloudflared")?
        }
    };
    if sha256_hex(&binary) != asset.binary_sha256 {
        bail!("the cloudflared unpacked from {url} isn't the one OmniMem pins");
    }
    let folder = path.parent().expect("the download has a folder");
    std::fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))?;
    let beside = folder.join(format!(".download.{}", std::process::id()));
    std::fs::write(&beside, &binary).with_context(|| format!("writing {}", beside.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&beside, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("making {} executable", beside.display()))?;
    }
    std::fs::rename(&beside, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(path.to_path_buf())
}

/// The one regular file called `name` (or `./name`) in a tar archive. The
/// archive's hash has been checked before this sees it.
fn untar_one(tar: &[u8], name: &str) -> Result<Vec<u8>> {
    let mut at = 0;
    while at + 512 <= tar.len() {
        let header = &tar[at..at + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let field = |range: std::ops::Range<usize>| {
            let raw = &header[range];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            String::from_utf8_lossy(&raw[..end]).trim().to_owned()
        };
        let entry = field(0..100);
        let size = usize::from_str_radix(&field(124..136), 8)
            .map_err(|_| anyhow!("the cloudflared archive is damaged"))?;
        let kind = header[156];
        let body = at + 512;
        if body + size > tar.len() {
            bail!("the cloudflared archive is damaged");
        }
        if matches!(kind, b'0' | 0) && entry.trim_start_matches("./") == name {
            return Ok(tar[body..body + size].to_vec());
        }
        at = body + size.div_ceil(512) * 512;
    }
    bail!("the cloudflared archive has no {name} in it")
}

/// The config file OmniMem hands `cloudflared`: its own, so no other is read.
pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("cloudflared.yml")
}

/// Write [`config_path`]. One harmless setting: `cloudflared` calls an
/// empty file an error.
pub fn write_config(data_dir: &Path) -> Result<PathBuf> {
    let path = config_path(data_dir);
    let wanted = "# Written by OmniMem for OmniMem Cloud's tunnel. Its settings are on the\n\
                  # command line; this file only keeps any other config.yml from being read.\n\
                  no-autoupdate: true\n";
    if std::fs::read_to_string(&path).ok().as_deref() != Some(wanted) {
        crate::cloud::keep_private(&path, wanted.as_bytes())?;
    }
    Ok(path)
}

/// One run of `cloudflared`: what, for which tunnel, forwarding where.
#[derive(Clone)]
pub struct Launch {
    pub program: PathBuf,
    pub config: PathBuf,
    /// The loopback port OmniMem's tunnel listener has.
    pub port: u16,
    pub token: String,
    /// Where the running process's id is kept, so one a crash left behind
    /// can be ended next time (macOS has nothing like Linux's parent-death
    /// signal or Windows's jobs).
    pub pid_file: Option<PathBuf>,
}

impl std::fmt::Debug for Launch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launch")
            .field("program", &self.program)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// The arguments, which never hold the token.
pub fn arguments(launch: &Launch) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["tunnel".into(), "--config".into()];
    args.push(launch.config.clone().into_os_string());
    args.extend(
        [
            "--no-autoupdate",
            "--output",
            "json",
            "--loglevel",
            "info",
            "--grace-period",
            "5s",
            "run",
            "--url",
        ]
        .map(OsString::from),
    );
    args.push(format!("http://127.0.0.1:{}", launch.port).into());
    args
}

/// Settings of `cloudflared`'s own a child would otherwise inherit from
/// OmniMem's environment, any of which could change what it runs or how
/// much it logs. The variable names come from the environment; no setting
/// of OmniMem's is read here.
fn inherited_tunnel_settings() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            name.to_str()
                .is_some_and(|n| n.starts_with("TUNNEL_") || n == "NO_AUTOUPDATE")
        })
        .collect()
}

/// The command for a launch: the token in `TUNNEL_TOKEN` and nowhere else.
pub fn command(launch: &Launch) -> std::process::Command {
    let mut command = std::process::Command::new(&launch.program);
    command.args(arguments(launch));
    for name in inherited_tunnel_settings() {
        command.env_remove(name);
    }
    command
        .env("TUNNEL_TOKEN", &launch.token)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window from the windowed desktop app.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id();
        // SAFETY: the closure runs in the child between fork and exec. It
        // calls prctl and getppid, which are async-signal-safe, and builds
        // its errors from numbers, so it allocates nothing and takes no lock.
        unsafe {
            command.pre_exec(move || {
                // Ended with OmniMem, even when OmniMem is killed outright.
                // The signal follows the thread that forks, which is one of
                // the runtime's workers, alive as long as OmniMem is.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // OmniMem went before the line above took hold.
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    command
}

/// On Windows, a job that ends every process in it when OmniMem's handle
/// to it closes, which happens however OmniMem ends.
#[cfg(windows)]
fn contain(child: &tokio::process::Child) {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // The handle as a number, since a raw pointer can't sit in a static.
    // Never closed: it goes with the process, which is the point.
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| {
        // SAFETY: CreateJobObjectW takes no attributes and no name (both
        // null is documented), and the limits are a zeroed plain struct with
        // one flag set, passed with its own size.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return 0;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 { 0 } else { job as usize }
        }
    });
    if job == 0 {
        warn!("cloudflared isn't tied to OmniMem's lifetime: no job object");
        return;
    }
    if let Some(process) = child.raw_handle() {
        // SAFETY: both handles are live: the job's is never closed, and the
        // child's belongs to `child`, borrowed for this call.
        let assigned = unsafe { AssignProcessToJobObject(job as HANDLE, process as HANDLE) };
        if assigned == 0 {
            warn!("cloudflared isn't tied to OmniMem's lifetime: not in the job");
        }
    }
}

/// How `cloudflared` is doing, as the supervisor reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Started, or reconnecting: no connection to Cloudflare yet.
    Starting,
    /// At least one connection to Cloudflare's edge is registered.
    Connected,
    /// It stopped, or couldn't start, and is tried again.
    Problem(String),
}

/// What the supervisor keeps of a run's log.
#[derive(Default)]
struct Log {
    connections: u32,
    last_error: Option<String>,
}

impl Log {
    /// Log one line from `cloudflared` at a level of OmniMem's, and say what
    /// it changes. Its routine info lines go to debug.
    fn read(&mut self, line: &str) -> Option<Phase> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(line) else {
            info!("cloudflared: {line}");
            return None;
        };
        let level = fields
            .get("level")
            .and_then(|v| v.as_str())
            .unwrap_or("info");
        let message = fields
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let text = match fields.get("error").and_then(|v| v.as_str()) {
            Some(problem) => format!("{message}: {problem}"),
            None => message.to_owned(),
        };
        match message {
            "Registered tunnel connection" => {
                self.connections += 1;
                info!(connections = self.connections, "cloudflared: {text}");
                return Some(Phase::Connected);
            }
            "Unregistered tunnel connection" | "Connection terminated" => {
                self.connections = self.connections.saturating_sub(1);
                info!(connections = self.connections, "cloudflared: {text}");
                return (self.connections == 0).then_some(Phase::Starting);
            }
            "Starting tunnel" => info!("cloudflared: {text}"),
            _ => match level {
                "error" | "fatal" | "panic" => {
                    if level == "error" {
                        warn!("cloudflared: {text}");
                    } else {
                        error!("cloudflared: {text}");
                    }
                    self.last_error = Some(text);
                }
                "warn" => warn!("cloudflared: {text}"),
                _ => debug!("cloudflared: {text}"),
            },
        }
        None
    }
}

/// How long after `cloudflared` stops it is started again, at first and at
/// most; a run longer than the most starts the waits over.
const RETRY: (Duration, Duration) = if cfg!(test) {
    (Duration::from_millis(100), Duration::from_secs(1))
} else {
    (Duration::from_secs(2), Duration::from_mins(5))
};
/// How long `cloudflared` has to go after SIGTERM: a little over its grace.
#[cfg(unix)]
const STOP_WITHIN: Duration = Duration::from_secs(7);

/// Keep `cloudflared` running for `launch` until `stop`, restarting it with
/// a growing wait whenever it ends, and saying how it is doing. Returns
/// once it has stopped, with the process gone.
pub async fn supervise(launch: &Launch, stop: &CancellationToken, say: &(dyn Fn(Phase) + Sync)) {
    let mut wait = RETRY.0;
    while !stop.is_cancelled() {
        say(Phase::Starting);
        let started = Instant::now();
        let Some(problem) = run_once(launch, stop, say).await else {
            return;
        };
        if started.elapsed() > RETRY.1 {
            wait = RETRY.0;
        }
        warn!(
            retry_in_ms = wait.as_millis() as u64,
            "OmniMem Cloud's tunnel is down: {problem}"
        );
        say(Phase::Problem(problem));
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(RETRY.1);
    }
}

/// One run: `None` when it was stopped, else why it ended by itself.
async fn run_once(
    launch: &Launch,
    stop: &CancellationToken,
    say: &(dyn Fn(Phase) + Sync),
) -> Option<String> {
    if let Some(pid_file) = &launch.pid_file {
        end_leftover(pid_file);
    }
    let mut child = match tokio::process::Command::from(command(launch))
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            return Some(format!("could not start {}: {e}", launch.program.display()));
        }
    };
    #[cfg(windows)]
    contain(&child);
    if let (Some(pid_file), Some(pid)) = (&launch.pid_file, child.id()) {
        let _ = std::fs::write(pid_file, pid.to_string());
    }
    let ended = watch(&mut child, stop, say).await;
    if let Some(pid_file) = &launch.pid_file {
        let _ = std::fs::remove_file(pid_file);
    }
    ended
}

/// Read a running `cloudflared`'s output until it ends or `stop`.
async fn watch(
    child: &mut tokio::process::Child,
    stop: &CancellationToken,
    say: &(dyn Fn(Phase) + Sync),
) -> Option<String> {
    let (lines, mut read) = tokio::sync::mpsc::unbounded_channel::<String>();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
    ]
    .into_iter()
    .flatten()
    {
        let lines = lines.clone();
        tokio::spawn(async move {
            let mut reader = tokio::io::BufReader::new(stream).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(lines);
    let mut log = Log::default();
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => {
                end(child).await;
                return None;
            }
            Some(line) = read.recv() => {
                if let Some(phase) = log.read(&line) {
                    say(phase);
                }
            }
            status = child.wait() => {
                // What it said on the way out is the reason.
                let drain = tokio::time::sleep(Duration::from_millis(200));
                tokio::pin!(drain);
                loop {
                    tokio::select! {
                        () = &mut drain => break,
                        line = read.recv() => match line {
                            Some(line) => { log.read(&line); }
                            None => break,
                        },
                    }
                }
                let status = status.map_or_else(|e| e.to_string(), |s| s.to_string());
                return Some(match log.last_error {
                    Some(said) => format!("cloudflared stopped ({status}): {said}"),
                    None => format!("cloudflared stopped ({status})"),
                });
            }
        }
    }
}

/// End a `cloudflared` an earlier OmniMem started and didn't stop (it was
/// killed outright, say), if the id in `pid_file` is still a `cloudflared`.
fn end_leftover(pid_file: &Path) {
    let Some(pid) = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    else {
        return;
    };
    let _ = std::fs::remove_file(pid_file);
    #[cfg(unix)]
    {
        let named = std::process::Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
        if named.is_some_and(|name| name.ends_with("cloudflared")) {
            warn!(pid, "ending a cloudflared an earlier OmniMem left running");
            // SAFETY: kill only sends a signal, to a process that `ps` has
            // just named cloudflared.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Stop a running `cloudflared`: SIGTERM, which it answers within its grace
/// period, then a kill if it hasn't gone. On Windows, a kill.
async fn end(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: kill only sends a signal; the pid is our own child's, not
        // yet waited for, so it can't have been reused.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        if tokio::time::timeout(STOP_WITHIN, child.wait())
            .await
            .is_ok()
        {
            return;
        }
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod tests;
