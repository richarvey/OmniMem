//! Bringing up an outbound WireGuard tunnel from a wg-quick(8) config file,
//! so a server in front of which a proxy (Traefik, say) runs can reach
//! OmniMem down the tunnel: `*.tunnel.example` on 443 there, forwarded to
//! this machine's address on the tunnel, where OmniMem listens.
//!
//! The config file holds a private key, so a file anyone else can read is
//! refused. Everything runs as argument vectors through [`Runner`], never a
//! shell, so nothing in the config can become a command. On Linux the
//! primary path is `wg-quick` (the service needs CAP_NET_ADMIN, which the
//! cloud image's drop-in grants); elsewhere `wireguard-go` plus `wg setconf`
//! is used, which needs only the TUN device.
//!
//! Settings, read through `omnimem_core::env` like every other:
//! `WIREGUARD_CONFIG_FILE` (a wg-quick config file, mode 0600) turns the
//! tunnel on at start, and `WIREGUARD_HANDSHAKE_TIMEOUT` (seconds, default
//! 30) bounds the wait for the first handshake. A tunnel that cannot come
//! up is an error, not a warning: serving as if it were up would be the
//! worse surprise.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long to wait for a handshake when nothing says otherwise.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest a handshake wait may be set to.
pub const MAX_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(600);

/// `WIREGUARD_CONFIG_FILE`, when set.
pub fn config_file_from_env() -> Option<PathBuf> {
    omnimem_core::env::var("WIREGUARD_CONFIG_FILE")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `WIREGUARD_HANDSHAKE_TIMEOUT`, clamped to [1, 600] seconds.
pub fn handshake_timeout_from_env() -> Duration {
    omnimem_core::env::var("WIREGUARD_HANDSHAKE_TIMEOUT")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|secs| Duration::from_secs(secs.clamp(1, MAX_HANDSHAKE_TIMEOUT.as_secs())))
        .unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT)
}

/// The interface name for a config file's stem: 1 to 15 characters of
/// letters, digits and underscores, starting with a letter, as IFNAMSIZ
/// and `wg-quick` allow.
pub fn iface_name(stem: &str) -> Result<String, String> {
    let ok = !stem.is_empty()
        && stem.len() <= 15
        && stem.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(stem.to_owned())
    } else {
        Err(format!(
            "{stem:?} is not an interface name: 1 to 15 letters, digits and underscores, starting with a letter"
        ))
    }
}

/// One `[Peer]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    pub preshared_key: Option<String>,
    pub persistent_keepalive: Option<u16>,
}

/// A parsed wg-quick config: the `[Interface]` section and its peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub private_key: String,
    /// The tunnel addresses, as CIDRs (`10.66.66.2/32`).
    pub addresses: Vec<String>,
    pub peers: Vec<Peer>,
}

/// Parse a wg-quick INI config. Unknown keys are ignored, as `wg-quick`
/// ignores them; anything the tunnel needs and is missing is an error.
pub fn parse(raw: &str) -> Result<Parsed, String> {
    let mut private_key = None;
    let mut addresses = Vec::new();
    let mut peers: Vec<Peer> = Vec::new();
    let mut peer: Option<Peer> = None;
    let mut section = String::new();
    for (n, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(p) = peer.take() {
                peers.push(p);
            }
            section = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {}: not `Key = Value`: {line:?}", n + 1));
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match (section.as_str(), key.as_str()) {
            ("interface", "privatekey") => private_key = Some(value.to_owned()),
            ("interface", "address") => {
                for addr in value.split(',') {
                    let addr = addr.trim();
                    if !addr.is_empty() {
                        addresses.push(addr.to_owned());
                    }
                }
            }
            ("peer", "publickey") => {
                peer.get_or_insert_with(new_peer).public_key = value.to_owned()
            }
            ("peer", "endpoint") => peer.get_or_insert_with(new_peer).endpoint = value.to_owned(),
            ("peer", "allowedips") => {
                peer.get_or_insert_with(new_peer).allowed_ips = value
                    .split(',')
                    .map(|a| a.trim().to_owned())
                    .filter(|a| !a.is_empty())
                    .collect();
            }
            ("peer", "presharedkey") => {
                peer.get_or_insert_with(new_peer).preshared_key = Some(value.to_owned())
            }
            ("peer", "persistentkeepalive") => {
                let keepalive = value.parse::<u16>().map_err(|_| {
                    format!(
                        "line {}: PersistentKeepalive is not a whole number: {value:?}",
                        n + 1
                    )
                })?;
                peer.get_or_insert_with(new_peer).persistent_keepalive = Some(keepalive);
            }
            _ => {} // ListenPort, MTU, DNS, Table, PostUp... wg-quick's, not the tunnel's.
        }
    }
    if let Some(p) = peer.take() {
        peers.push(p);
    }
    let private_key = private_key.ok_or("no [Interface] PrivateKey")?;
    if !is_base64_key(&private_key) {
        return Err("PrivateKey is not a 44-character base64 key".to_owned());
    }
    if addresses.is_empty() {
        return Err(
            "no [Interface] Address, so there is nothing to listen on down the tunnel".to_owned(),
        );
    }
    for addr in &addresses {
        if cidr(addr).is_none() {
            return Err(format!(
                "Address {addr:?} is not an address with a prefix length, like 10.66.66.2/32"
            ));
        }
    }
    if peers.is_empty() {
        return Err("no [Peer] section, so there is no server to call out to".to_owned());
    }
    for p in &peers {
        if !is_base64_key(&p.public_key) {
            return Err("a [Peer] PublicKey is not a 44-character base64 key".to_owned());
        }
        if p.endpoint.is_empty() {
            return Err("a [Peer] has no Endpoint host:port to call out to".to_owned());
        }
        let port_ok = p
            .endpoint
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        if !port_ok {
            return Err(format!("Endpoint {:?} is not a host:port", p.endpoint));
        }
        if p.allowed_ips.is_empty() {
            return Err(
                "a [Peer] has no AllowedIPs, so no traffic would go down the tunnel".to_owned(),
            );
        }
    }
    Ok(Parsed {
        private_key,
        addresses,
        peers,
    })
}

fn new_peer() -> Peer {
    Peer {
        public_key: String::new(),
        endpoint: String::new(),
        allowed_ips: Vec::new(),
        preshared_key: None,
        persistent_keepalive: None,
    }
}

fn is_base64_key(s: &str) -> bool {
    s.len() == 44
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
}

/// An address with a prefix length, or `None`.
fn cidr(s: &str) -> Option<(IpAddr, u8)> {
    let (addr, prefix) = s.split_once('/')?;
    let addr: IpAddr = addr.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    let max = if addr.is_ipv4() { 32 } else { 128 };
    (prefix <= max).then_some((addr, prefix))
}

/// The first tunnel address as a bare IP, which is what OmniMem binds to
/// when nothing says otherwise.
pub fn first_address(parsed: &Parsed) -> Option<IpAddr> {
    parsed
        .addresses
        .first()
        .and_then(|a| cidr(a))
        .map(|(ip, _)| ip)
}

/// The config in `wg setconf` format (what `wg-quick strip` emits), for the
/// `wireguard-go` path where there is no `wg-quick` to do it.
pub fn strip_for_setconf(parsed: &Parsed) -> String {
    let mut out = format!("private-key={}\n", parsed.private_key);
    for p in &parsed.peers {
        out.push_str(&format!("public-key={}\n", p.public_key));
        if let Some(psk) = &p.preshared_key {
            out.push_str(&format!("preshared-key={psk}\n"));
        }
        out.push_str(&format!("endpoint={}\n", p.endpoint));
        out.push_str(&format!("allowed-ips={}\n", p.allowed_ips.join(",")));
        if let Some(keepalive) = p.persistent_keepalive {
            out.push_str(&format!("persistent-keepalive={keepalive}\n"));
        }
        out.push('\n');
    }
    out
}

/// The operating system's way of making a tunnel, kept separate so a test
/// can ask for either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Other
        }
    }
}

/// What a finished command said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs commands. Every call is a program and an argument vector; nothing
/// is ever a shell line.
pub trait Runner {
    fn output(&self, program: &str, args: &[&str]) -> Result<CmdOutput, String>;
    /// Start a long-running child (the `wireguard-go` process).
    fn spawn(&self, program: &str, args: &[&str]) -> Result<Child, String>;
}

/// The real runner: `std::process::Command`, no shell anywhere.
pub struct RealRunner;

impl Runner for RealRunner {
    fn output(&self, program: &str, args: &[&str]) -> Result<CmdOutput, String> {
        let out = Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("could not run {program}: {e}"))?;
        Ok(CmdOutput {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn spawn(&self, program: &str, args: &[&str]) -> Result<Child, String> {
        Command::new(program)
            .args(args)
            .spawn()
            .map_err(|e| format!("could not run {program}: {e}"))
    }
}

/// What `wg show <iface> dump` says about one peer, minus the keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub peer: String,
    pub endpoint: String,
    pub allowed_ips: String,
    /// Seconds since the last handshake, or `None` when there has been none.
    pub handshake_age: Option<u64>,
    pub rx: u64,
    pub tx: u64,
}

/// What `wg show <iface> dump` says about the tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub interface: String,
    pub listen_port: Option<u16>,
    pub peers: Vec<PeerStatus>,
}

/// Parse `wg show <iface> dump` output. The interface line's private key is
/// read and dropped: it never leaves this function.
pub fn parse_dump(interface: &str, dump: &str, now: u64) -> Status {
    let mut listen_port = None;
    let mut peers = Vec::new();
    for (i, line) in dump.lines().enumerate() {
        let f: Vec<&str> = line.split('\t').collect();
        if i == 0 && f.len() >= 4 {
            listen_port = f[3].parse().ok();
            continue;
        }
        if f.len() >= 8 {
            peers.push(PeerStatus {
                peer: f[0].to_owned(),
                endpoint: f[2].to_owned(),
                allowed_ips: f[3].to_owned(),
                handshake_age: f[4]
                    .parse::<u64>()
                    .ok()
                    .filter(|&t| t > 0)
                    .map(|t| now.saturating_sub(t)),
                rx: f[5].parse().unwrap_or(0),
                tx: f[6].parse().unwrap_or(0),
            });
        }
    }
    Status {
        interface: interface.to_owned(),
        listen_port,
        peers,
    }
}

/// The commands that bring a tunnel up on `os`, in order. `wg-quick` where
/// it exists (Linux, with CAP_NET_ADMIN); `wireguard-go` plus `wg setconf`
/// elsewhere.
pub fn bring_up(os: Os, iface: &str, conf: &Path, stripped: &Path) -> Vec<(String, Vec<String>)> {
    let conf = conf.display().to_string();
    match os {
        Os::Linux => vec![("wg-quick".to_owned(), vec!["up".to_owned(), conf])],
        Os::Mac | Os::Other => vec![
            ("wireguard-go".to_owned(), vec![iface.to_owned()]),
            (
                "wg".to_owned(),
                vec![
                    "setconf".to_owned(),
                    iface.to_owned(),
                    stripped.display().to_string(),
                ],
            ),
        ],
    }
}

/// The commands that assign the tunnel address and raise the link, after
/// `wireguard-go` has made the device.
pub fn raise_link(os: Os, iface: &str, address_cidr: &str) -> Vec<(String, Vec<String>)> {
    match os {
        Os::Linux => vec![
            (
                "ip".to_owned(),
                vec![
                    "address".to_owned(),
                    "add".to_owned(),
                    address_cidr.to_owned(),
                    "dev".to_owned(),
                    iface.to_owned(),
                ],
            ),
            (
                "ip".to_owned(),
                vec![
                    "link".to_owned(),
                    "set".to_owned(),
                    "dev".to_owned(),
                    iface.to_owned(),
                    "up".to_owned(),
                ],
            ),
        ],
        Os::Mac | Os::Other => {
            let addr = address_cidr.split('/').next().unwrap_or(address_cidr);
            vec![(
                "ifconfig".to_owned(),
                vec![
                    iface.to_owned(),
                    "inet".to_owned(),
                    addr.to_owned(),
                    addr.to_owned(),
                    "up".to_owned(),
                ],
            )]
        }
    }
}

/// The commands that take a tunnel down.
pub fn bring_down(os: Os, iface: &str, conf: &Path) -> Vec<(String, Vec<String>)> {
    match os {
        Os::Linux => vec![(
            "wg-quick".to_owned(),
            vec!["down".to_owned(), conf.display().to_string()],
        )],
        Os::Mac => vec![
            (
                "ifconfig".to_owned(),
                vec![iface.to_owned(), "down".to_owned()],
            ),
            (
                "ip".to_owned(),
                vec!["link".to_owned(), "del".to_owned(), iface.to_owned()],
            ),
        ],
        Os::Other => vec![(
            "ip".to_owned(),
            vec!["link".to_owned(), "del".to_owned(), iface.to_owned()],
        )],
    }
}

/// `wg show <iface> dump`, parsed. Never includes a private key.
pub fn status(iface: &str, runner: &dyn Runner) -> Result<Status, String> {
    let out = runner.output("wg", &["show", iface, "dump"])?;
    if !out.ok {
        return Err(format!("wg show {iface} failed: {}", out.stderr.trim()));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Ok(parse_dump(iface, &out.stdout, now))
}

/// A tunnel that is up. Dropping it takes it down.
pub struct Tunnel {
    iface: String,
    conf: PathBuf,
    stripped: Option<PathBuf>,
    address: IpAddr,
    child: Option<Child>,
    os: Os,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The child process has no Debug; the rest says what matters.
        f.debug_struct("Tunnel")
            .field("iface", &self.iface)
            .field("conf", &self.conf)
            .field("address", &self.address)
            .field("os", &self.os)
            .finish_non_exhaustive()
    }
}

impl Tunnel {
    /// The interface name.
    pub fn iface(&self) -> &str {
        &self.iface
    }

    /// The address OmniMem should bind to be reachable down the tunnel.
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// The config file the tunnel came up from.
    pub fn conf_path(&self) -> &Path {
        &self.conf
    }

    /// Bring the tunnel in `conf` up and wait for a handshake, refusing to
    /// go on without one. The file must be readable by this process alone:
    /// it holds a private key.
    pub fn start(
        conf: &Path,
        handshake_timeout: Duration,
        runner: &dyn Runner,
    ) -> Result<Tunnel, String> {
        let os = Os::current();
        if os == Os::Other {
            return Err("WireGuard tunnels are supported on Linux and macOS".to_owned());
        }
        let meta = std::fs::metadata(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(format!(
                    "{} is readable by group or others (mode {mode:o}); it holds a private key, so chmod 600 it",
                    conf.display()
                ));
            }
        }
        let raw = std::fs::read_to_string(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
        let parsed = parse(&raw)?;
        let address = first_address(&parsed).ok_or("no usable Address in the config")?;
        let stem = conf
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("the config file has no name to take the interface from")?;
        let iface = iface_name(stem)?;

        // The wireguard-go path needs the config in setconf form beside it.
        let stripped = if os == Os::Linux {
            None
        } else {
            let stripped = conf.with_extension("setconf");
            write_private(&stripped, &strip_for_setconf(&parsed))?;
            Some(stripped)
        };

        let mut child = None;
        for (program, args) in bring_up(os, &iface, conf, stripped.as_deref().unwrap_or(conf)) {
            if program == "wireguard-go" {
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                child = Some(runner.spawn(&program, &refs)?);
            } else {
                run_checked(runner, &program, &args)?;
            }
        }
        if os != Os::Linux {
            for (program, args) in raise_link(os, &iface, &parsed.addresses[0]) {
                run_checked(runner, &program, &args)?;
            }
        }

        // Wait for the first handshake: a tunnel nobody shook hands with
        // carries nothing.
        let deadline = std::time::Instant::now() + handshake_timeout;
        loop {
            let out = runner.output("wg", &["show", &iface, "latest-handshakes"])?;
            if out.ok
                && out
                    .stdout
                    .split('\t')
                    .any(|f| f.parse::<u64>().is_ok_and(|t| t > 0))
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let down = Tunnel {
                    iface: iface.clone(),
                    conf: conf.to_path_buf(),
                    stripped: stripped.clone(),
                    address,
                    child: child.take(),
                    os,
                };
                down.stop(runner);
                return Err(format!(
                    "no WireGuard handshake on {iface} within {}s; check the Endpoint and that the server's firewall lets its UDP port in",
                    handshake_timeout.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_secs(1));
        }

        Ok(Tunnel {
            iface,
            conf: conf.to_path_buf(),
            stripped,
            address,
            child,
            os,
        })
    }

    /// `wg show <iface> dump`, parsed. Never includes a private key.
    pub fn status(&self, runner: &dyn Runner) -> Result<Status, String> {
        status(&self.iface, runner)
    }

    /// Take the tunnel down. Called by `Drop` as well, so a service that
    /// stops for any reason leaves no interface behind.
    pub fn stop(mut self, runner: &dyn Runner) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for (program, args) in bring_down(self.os, &self.iface, &self.conf) {
            let _ = run_checked(runner, &program, &args);
        }
        if let Some(stripped) = &self.stripped {
            let _ = std::fs::remove_file(stripped);
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let runner = RealRunner;
        for (program, args) in bring_down(self.os, &self.iface, &self.conf) {
            let _ = run_checked(&runner, &program, &args);
        }
        if let Some(stripped) = &self.stripped {
            let _ = std::fs::remove_file(stripped);
        }
    }
}

fn write_private(path: &Path, contents: &str) -> Result<(), String> {
    std::fs::write(path, contents).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn run_checked(runner: &dyn Runner, program: &str, args: &[String]) -> Result<(), String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = runner.output(program, &refs)?;
    if !out.ok {
        return Err(format!(
            "{program} {} failed: {}",
            args.join(" "),
            out.stderr.trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    const PEER_KEY: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";
    const VALID: &str = "[Interface]\nPrivateKey = MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=\nAddress = 10.66.66.2/32, fd66:66::2/128\n\n[Peer]\nPublicKey = ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=\nEndpoint = wg.example.com:51820\nAllowedIPs = 0.0.0.0/0\nPersistentKeepalive = 25\n";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("omnimem-wireguard-{name}-{}", std::process::id()))
            .join(format!("omnimem-wireguard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_valid_config_parses_with_its_peers() {
        let p = parse(VALID).unwrap();
        assert_eq!(p.private_key, KEY);
        assert_eq!(p.addresses, ["10.66.66.2/32", "fd66:66::2/128"]);
        assert_eq!(p.peers.len(), 1);
        assert_eq!(p.peers[0].endpoint, "wg.example.com:51820");
        assert_eq!(p.peers[0].persistent_keepalive, Some(25));
        assert_eq!(
            first_address(&p),
            Some("10.66.66.2".parse::<IpAddr>().unwrap())
        );
        // Comments, blank lines and wg-quick-only keys are ignored.
        let with_noise = format!("# a comment\n{VALID}ListenPort = 51821\nMTU = 1420\n");
        assert!(parse(&with_noise).is_ok());
    }

    #[test]
    fn the_failures_say_what_is_missing() {
        assert!(
            parse("[Interface]\nAddress = 10.0.0.2/32\n")
                .unwrap_err()
                .contains("PrivateKey")
        );
        assert!(
            parse(&format!("[Interface]\nPrivateKey = {KEY}\n"))
                .unwrap_err()
                .contains("Address")
        );
        let no_peer = format!("[Interface]\nPrivateKey = {KEY}\nAddress = 10.0.0.2/32\n");
        assert!(parse(&no_peer).unwrap_err().contains("no [Peer]"));
        let bad_key = VALID.replace(KEY, "short");
        assert!(parse(&bad_key).unwrap_err().contains("44-character"));
        let bad_addr = VALID.replace("10.66.66.2/32", "10.66.66.2/99");
        assert!(parse(&bad_addr).unwrap_err().contains("prefix length"));
        let bad_endpoint = VALID.replace("wg.example.com:51820", "wg.example.com");
        assert!(parse(&bad_endpoint).unwrap_err().contains("host:port"));
        let no_allowed = VALID.replace("AllowedIPs = 0.0.0.0/0\n", "");
        assert!(parse(&no_allowed).unwrap_err().contains("AllowedIPs"));
        assert!(parse("not ini at all").unwrap_err().contains("Key = Value"));
        let bad_keepalive = VALID.replace("25", "often");
        assert!(
            parse(&bad_keepalive)
                .unwrap_err()
                .contains("PersistentKeepalive")
        );
    }

    #[test]
    fn interface_names_follow_ifnamsiz() {
        assert_eq!(iface_name("omnimem").unwrap(), "omnimem");
        assert!(iface_name("wg0").is_ok());
        assert!(
            iface_name("0wg")
                .unwrap_err()
                .contains("starting with a letter")
        );
        assert!(
            iface_name("this-name-is-way-too-long")
                .unwrap_err()
                .contains("15")
        );
        assert!(
            iface_name("has-dash")
                .unwrap_err()
                .contains("interface name")
        );
    }

    #[test]
    fn setconf_stripping_keeps_what_wg_needs_and_drops_the_rest() {
        let p = parse(VALID).unwrap();
        let s = strip_for_setconf(&p);
        assert!(s.contains(&format!("private-key={KEY}")));
        assert!(s.contains(&format!("public-key={PEER_KEY}")));
        assert!(s.contains("endpoint=wg.example.com:51820"));
        assert!(s.contains("allowed-ips=0.0.0.0/0"));
        assert!(s.contains("persistent-keepalive=25"));
        assert!(!s.contains("Address"));
        assert!(!s.contains("[Interface]"));
    }

    #[test]
    fn dump_parsing_drops_the_private_key_and_ages_the_handshake() {
        let now = 1_800_000_000;
        let dump = "wg0\tPRIVATEKEYNEVERLEAVES\tpubkey\t51820\toff\npeer1\tpsk\t1.2.3.4:51820\t10.0.0.0/8\t1799999900\t1024\t2048\t25\npeer2\t(none)\t[::1]:51820\t::/0\t0\t0\t0\t0\n";
        let s = parse_dump("wg0", dump, now);
        assert_eq!(s.listen_port, Some(51820));
        assert_eq!(s.peers.len(), 2);
        assert_eq!(s.peers[0].handshake_age, Some(100));
        assert_eq!(s.peers[0].rx, 1024);
        assert_eq!(
            s.peers[1].handshake_age, None,
            "a zero handshake is no handshake"
        );
        assert!(!format!("{s:?}").contains("PRIVATEKEYNEVERLEAVES"));
    }

    #[test]
    fn bring_up_commands_are_argument_vectors_per_os() {
        let conf = Path::new("/data/wireguard/omnimem.conf");
        let linux = bring_up(Os::Linux, "omnimem", conf, conf);
        assert_eq!(
            linux,
            [(
                "wg-quick".to_owned(),
                vec!["up".to_owned(), conf.display().to_string()]
            )]
        );
        let mac = bring_up(Os::Mac, "omnimem", conf, Path::new("/tmp/omnimem.setconf"));
        assert_eq!(
            mac[0],
            ("wireguard-go".to_owned(), vec!["omnimem".to_owned()])
        );
        assert_eq!(
            mac[1],
            (
                "wg".to_owned(),
                vec![
                    "setconf".to_owned(),
                    "omnimem".to_owned(),
                    "/tmp/omnimem.setconf".to_owned()
                ]
            )
        );
        assert_eq!(raise_link(Os::Linux, "omnimem", "10.66.66.2/32")[0].0, "ip");
        assert_eq!(
            raise_link(Os::Mac, "omnimem", "10.66.66.2/32")[0].0,
            "ifconfig"
        );
        let down = bring_down(Os::Linux, "omnimem", conf);
        assert_eq!(down[0].0, "wg-quick");
        assert_eq!(down[0].1[0], "down");
    }

    /// A runner that answers `wg show ... latest-handshakes` from a queue
    /// and records every call.
    struct Fake {
        log: Mutex<Vec<String>>,
        handshakes: Mutex<Vec<u64>>,
    }

    impl Fake {
        fn new(handshakes: Vec<u64>) -> Self {
            Self {
                log: Mutex::new(Vec::new()),
                handshakes: Mutex::new(handshakes),
            }
        }
    }

    impl Runner for Fake {
        fn output(&self, program: &str, args: &[&str]) -> Result<CmdOutput, String> {
            let line = format!("{program} {}", args.join(" "));
            self.log.lock().unwrap().push(line);
            if program == "wg" && args[1] == "show" {
                let mut h = self.handshakes.lock().unwrap();
                let ts = if h.is_empty() { 0 } else { h.remove(0) };
                return Ok(CmdOutput {
                    ok: true,
                    stdout: format!("peer\t{ts}\n"),
                    stderr: String::new(),
                });
            }
            Ok(CmdOutput {
                ok: true,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        fn spawn(&self, program: &str, args: &[&str]) -> Result<Child, String> {
            Err(format!("no child for {program} {}", args.join(" ")))
        }
    }

    fn write_conf(dir: &Path, mode: u32) -> PathBuf {
        let conf = dir.join("omnimem.conf");
        std::fs::write(&conf, VALID).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        conf
    }

    #[cfg(unix)]
    #[test]
    fn a_world_readable_config_is_refused_before_anything_runs() {
        let dir = scratch("perms");
        let conf = write_conf(&dir, 0o644);
        let fake = Fake::new(vec![]);
        let err = Tunnel::start(&conf, Duration::from_secs(1), &fake)
            .err()
            .unwrap();
        assert!(err.contains("chmod 600"), "{err}");
        assert!(err.contains("private key"), "{err}");
        assert!(fake.log.lock().unwrap().is_empty(), "no command ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[test]
    fn a_tunnel_comes_up_with_wg_quick_and_a_handshake() {
        let dir = scratch("up");
        let conf = write_conf(&dir, 0o600);
        let fake = Fake::new(vec![0, 0, 1_800_000_000]);
        let tunnel = Tunnel::start(&conf, Duration::from_secs(10), &fake).unwrap();
        assert_eq!(tunnel.iface(), "omnimem");
        assert_eq!(tunnel.address(), "10.66.66.2".parse::<IpAddr>().unwrap());
        let log = fake.log.lock().unwrap();
        assert_eq!(log[0], format!("wg-quick up {}", conf.display()));
        assert!(
            log.iter()
                .any(|l| l.starts_with("wg show omnimem latest-handshakes"))
        );
        drop(tunnel);
        let log = fake.log.lock().unwrap();
        assert!(
            log.iter().any(|l| l.starts_with("wg-quick down")),
            "{log:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[test]
    fn no_handshake_within_the_timeout_is_an_error_and_takes_the_tunnel_down() {
        let dir = scratch("timeout");
        let conf = write_conf(&dir, 0o600);
        let fake = Fake::new(vec![]); // every poll answers 0
        let err = Tunnel::start(&conf, Duration::from_secs(2), &fake)
            .err()
            .unwrap();
        assert!(
            err.contains("no WireGuard handshake on omnimem within 2s"),
            "{err}"
        );
        let log = fake.log.lock().unwrap();
        assert!(
            log.iter().any(|l| l.starts_with("wg-quick down")),
            "{log:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_config_file_is_a_clear_error() {
        let fake = Fake::new(vec![]);
        let err = Tunnel::start(
            Path::new("/no/such/omnimem.conf"),
            Duration::from_secs(1),
            &fake,
        )
        .err()
        .unwrap();
        assert!(err.contains("/no/such/omnimem.conf"), "{err}");
        assert!(fake.log.lock().unwrap().is_empty());
    }
}
