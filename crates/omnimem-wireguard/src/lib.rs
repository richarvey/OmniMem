//! An outbound WireGuard tunnel, so a proxy on your own WireGuard server
//! (Traefik, say) can reach OmniMem down the tunnel: a name on 443 there,
//! forwarded to this machine's address on the tunnel.
//!
//! Linux only, with the kernel's WireGuard: `ip link add … type wireguard`,
//! `wg setconf`, an address, the link up and a route for each of the peer's
//! networks. That takes `CAP_NET_ADMIN` and netlink and nothing else, which
//! is what the service's drop-in grants. It is deliberately not `wg-quick`:
//! that wants root, runs a config's `PostUp` lines in a shell, and for
//! `AllowedIPs = 0.0.0.0/0` reroutes the whole machine. Here a config is
//! read into fields and written back out from them, so nothing in it can
//! become a command; hooks, `DNS` and `Table` are named as ignored; and a
//! default route is never installed.
//!
//! The config file holds a private key, so a file anyone else can read is
//! refused, and the key reaches `wg` on its standard input, never in an
//! argument or a second file. Every command is a program and an argument
//! vector through [`Runner`].
//!
//! `WIREGUARD_CONFIG_FILE` names the file, read through `omnimem_core::env`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Sent when a peer names no `PersistentKeepalive`. Without one an instance
/// that only calls out never shakes hands, and the server could not reach it
/// through a NAT if it did.
pub const DEFAULT_KEEPALIVE: u16 = 25;

/// The interface the panel and `omnimem-tunnel` use.
pub const DEFAULT_INTERFACE: &str = "omnimem";

/// `WIREGUARD_CONFIG_FILE`, when set.
pub fn config_file_from_env() -> Option<PathBuf> {
    omnimem_core::env::var("WIREGUARD_CONFIG_FILE")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The interface name for a config file's stem: 1 to 15 characters of
/// letters, digits and underscores, starting with a letter (IFNAMSIZ).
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

/// An address and its prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    /// `10.66.66.2/24`, or a bare address, which is one host.
    pub fn parse(text: &str) -> Option<Self> {
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text, None),
        };
        let addr: IpAddr = addr.trim().parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.trim().parse::<u8>().ok().filter(|p| *p <= max)?,
            None => max,
        };
        Some(Self { addr, prefix })
    }

    /// The network this is in: the address with its host bits cleared,
    /// which is how `ip route` wants a destination written.
    pub fn network(self) -> Self {
        let addr = match self.addr {
            IpAddr::V4(a) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V4(Ipv4Addr::from(u32::from(a) & mask))
            }
            IpAddr::V6(a) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V6(Ipv6Addr::from(u128::from(a) & mask))
            }
        };
        Self { addr, ..self }
    }

    pub fn is_default_route(self) -> bool {
        self.prefix == 0
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// One `[Peer]` section.
#[derive(Clone, PartialEq, Eq)]
pub struct Peer {
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<Cidr>,
    pub preshared_key: Option<String>,
    pub persistent_keepalive: Option<u16>,
}

/// A parsed config: the `[Interface]` section and its peers.
#[derive(Clone, PartialEq, Eq)]
pub struct Parsed {
    pub private_key: String,
    pub addresses: Vec<Cidr>,
    pub listen_port: Option<u16>,
    pub mtu: Option<u32>,
    pub peers: Vec<Peer>,
    /// Keys `wg-quick` would act on and OmniMem doesn't (`PostUp`, `DNS`…),
    /// for whoever pasted the config to be told about.
    pub ignored: Vec<String>,
}

// Hand-written so neither a private nor a preshared key can reach a log
// through `{:?}`.
impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("public_key", &self.public_key)
            .field("endpoint", &self.endpoint)
            .field("allowed_ips", &self.allowed_ips)
            .field("persistent_keepalive", &self.persistent_keepalive)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Parsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parsed")
            .field("addresses", &self.addresses)
            .field("listen_port", &self.listen_port)
            .field("mtu", &self.mtu)
            .field("peers", &self.peers)
            .field("ignored", &self.ignored)
            .finish_non_exhaustive()
    }
}

/// What `wg-quick` does with a config beyond the tunnel itself.
const IGNORED_KEYS: [&str; 8] = [
    "dns",
    "table",
    "preup",
    "postup",
    "predown",
    "postdown",
    "saveconfig",
    "fwmark",
];

/// Parse a wg-quick style config. Anything the tunnel needs and is missing
/// or malformed is an error that never quotes a key.
pub fn parse(raw: &str) -> Result<Parsed, String> {
    let mut private_key = None;
    let mut addresses = Vec::new();
    let mut listen_port = None;
    let mut mtu = None;
    let mut ignored: Vec<String> = Vec::new();
    let mut peers: Vec<Peer> = Vec::new();
    let mut section = String::new();
    for (n, line) in raw.lines().enumerate() {
        let at = n + 1;
        // A `#` starts a comment anywhere: no value here can hold one.
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            match section.as_str() {
                "interface" => {}
                "peer" => peers.push(Peer {
                    public_key: String::new(),
                    endpoint: String::new(),
                    allowed_ips: Vec::new(),
                    preshared_key: None,
                    persistent_keepalive: None,
                }),
                _ => {
                    return Err(format!(
                        "line {at}: a section other than [Interface] or [Peer]"
                    ));
                }
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {at}: not `Key = Value`"));
        };
        let name = key.trim();
        let key = name.to_ascii_lowercase();
        let value = value.trim();
        let number = |what: &str| format!("line {at}: {what} is not a whole number in range");
        match (section.as_str(), key.as_str()) {
            ("interface", "privatekey") => private_key = Some(value.to_owned()),
            ("interface", "address") => {
                for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                    addresses.push(Cidr::parse(part).ok_or_else(|| {
                        format!("line {at}: Address is not an address like 10.66.66.2/24")
                    })?);
                }
            }
            ("interface", "listenport") => {
                listen_port = Some(value.parse::<u16>().map_err(|_| number("ListenPort"))?);
            }
            ("interface", "mtu") => {
                let value = value.parse::<u32>().map_err(|_| number("MTU"))?;
                if !(576..=65_535).contains(&value) {
                    return Err(number("MTU"));
                }
                mtu = Some(value);
            }
            ("interface", key) if IGNORED_KEYS.contains(&key) => {
                if !ignored.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
                    ignored.push(name.to_owned());
                }
            }
            ("peer", key) => {
                let peer = peers
                    .last_mut()
                    .ok_or("a [Peer] setting before any [Peer]")?;
                match key {
                    "publickey" => value.clone_into(&mut peer.public_key),
                    "presharedkey" => peer.preshared_key = Some(value.to_owned()),
                    "endpoint" => value.clone_into(&mut peer.endpoint),
                    "allowedips" => {
                        for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                            peer.allowed_ips.push(Cidr::parse(part).ok_or_else(|| {
                                format!("line {at}: AllowedIPs is not a network like 10.66.66.0/24")
                            })?);
                        }
                    }
                    "persistentkeepalive" => {
                        peer.persistent_keepalive = match value {
                            "off" => Some(0),
                            _ => Some(
                                value
                                    .parse::<u16>()
                                    .map_err(|_| number("PersistentKeepalive"))?,
                            ),
                        };
                    }
                    _ => return Err(format!("line {at}: {name} is not a [Peer] setting")),
                }
            }
            ("interface", _) => {
                return Err(format!("line {at}: {name} is not an [Interface] setting"));
            }
            _ => return Err(format!("line {at}: a setting before [Interface] or [Peer]")),
        }
    }
    let private_key = private_key.ok_or("no [Interface] PrivateKey")?;
    if !is_key(&private_key) {
        return Err("PrivateKey is not a WireGuard key (44 characters of base64)".to_owned());
    }
    if addresses.is_empty() {
        return Err(
            "no [Interface] Address, so there is nothing to listen on down the tunnel".to_owned(),
        );
    }
    if peers.is_empty() {
        return Err("no [Peer] section, so there is no server to call out to".to_owned());
    }
    for peer in &peers {
        if !is_key(&peer.public_key) {
            return Err("a [Peer] PublicKey is not a WireGuard key".to_owned());
        }
        if peer.preshared_key.as_deref().is_some_and(|k| !is_key(k)) {
            return Err("a [Peer] PresharedKey is not a WireGuard key".to_owned());
        }
        if !is_endpoint(&peer.endpoint) {
            return Err(
                "a [Peer] needs an Endpoint to call out to, as host:port (wg.example.com:51820)"
                    .to_owned(),
            );
        }
        if peer.allowed_ips.is_empty() {
            return Err(
                "a [Peer] has no AllowedIPs, so nothing it sent would be accepted".to_owned(),
            );
        }
    }
    Ok(Parsed {
        private_key,
        addresses,
        listen_port,
        mtu,
        peers,
        ignored,
    })
}

/// 32 bytes as base64: 43 characters and one `=`.
fn is_key(text: &str) -> bool {
    text.len() == 44
        && text.ends_with('=')
        && text[..43]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
}

/// `host:port` or `[v6]:port`, with nothing a config line couldn't hold.
fn is_endpoint(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    port.parse::<u16>().is_ok_and(|p| p > 0)
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']' | '_'))
}

impl Parsed {
    /// The address OmniMem listens on down the tunnel: the first one.
    pub fn address(&self) -> IpAddr {
        self.addresses[0].addr
    }

    /// The config as `wg setconf` reads it: the keys, the peers and no more.
    /// It holds the private key, so it only ever goes to `wg`'s input.
    pub fn setconf(&self) -> String {
        use std::fmt::Write as _;
        let mut out = format!("[Interface]\nPrivateKey = {}\n", self.private_key);
        if let Some(port) = self.listen_port {
            let _ = writeln!(out, "ListenPort = {port}");
        }
        for peer in &self.peers {
            let _ = writeln!(out, "\n[Peer]\nPublicKey = {}", peer.public_key);
            if let Some(key) = &peer.preshared_key {
                let _ = writeln!(out, "PresharedKey = {key}");
            }
            let allowed: Vec<String> = peer.allowed_ips.iter().map(Cidr::to_string).collect();
            let _ = writeln!(out, "Endpoint = {}", peer.endpoint);
            let _ = writeln!(out, "AllowedIPs = {}", allowed.join(", "));
            let _ = writeln!(
                out,
                "PersistentKeepalive = {}",
                peer.persistent_keepalive.unwrap_or(DEFAULT_KEEPALIVE)
            );
        }
        out
    }

    /// The networks to route down the tunnel: each peer's `AllowedIPs`, less
    /// any default route (never installed) and any network an address of
    /// the interface already puts there.
    pub fn routes(&self) -> Vec<Cidr> {
        let connected: Vec<Cidr> = self.addresses.iter().map(|a| a.network()).collect();
        let mut routes: Vec<Cidr> = Vec::new();
        for network in self
            .peers
            .iter()
            .flat_map(|p| &p.allowed_ips)
            .map(|a| a.network())
        {
            if !network.is_default_route()
                && !connected.contains(&network)
                && !routes.contains(&network)
            {
                routes.push(network);
            }
        }
        routes
    }

    /// Whether a peer asks for everything (`0.0.0.0/0`), which is accepted
    /// from it but never made this machine's default route.
    pub fn skips_a_default_route(&self) -> bool {
        self.peers
            .iter()
            .flat_map(|p| &p.allowed_ips)
            .any(|a| a.is_default_route())
    }

    /// Whether the server's side of the tunnel has a route back. With a
    /// one-host `Address` and only a default route in `AllowedIPs` it
    /// doesn't, and replies to the proxy would leave by the wrong door.
    pub fn can_answer_the_peer(&self) -> bool {
        self.addresses.iter().any(|a| {
            let max = if a.addr.is_ipv4() { 32 } else { 128 };
            a.prefix < max
        }) || !self.routes().is_empty()
    }
}

/// What a finished command said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs commands. Every call is a program and an argument vector, with
/// what goes to its standard input when there is something; never a shell.
pub trait Runner: Send + Sync {
    fn run(&self, program: &str, args: &[&str], input: Option<&str>) -> Result<CmdOutput, String>;
}

/// Where `ip` and `wg` live when the PATH doesn't say (an app started from
/// a desktop has no `sbin` on it).
const SBIN: [&str; 4] = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"];

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(SBIN.iter().map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The real runner: `std::process::Command`.
pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&self, program: &str, args: &[&str], input: Option<&str>) -> Result<CmdOutput, String> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let path = find_program(program).ok_or_else(|| format!("{program} is not installed"))?;
        let mut child = Command::new(path)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not run {program}: {e}"))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            // A program that exits without reading closes the pipe; what it
            // said on the way out is the better error.
            let _ = stdin.write_all(input.as_bytes());
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("could not run {program}: {e}"))?;
        Ok(CmdOutput {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// `CAP_NET_ADMIN`'s bit in `/proc/self/status`'s `CapEff`.
const CAP_NET_ADMIN: u32 = 12;

fn has_net_admin(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .is_some_and(|caps| caps & (1 << CAP_NET_ADMIN) != 0)
}

/// Whether this process could bring a tunnel up at all, and if not, why in
/// words that say what to do. Asked before a config is saved, so the panel
/// never accepts one that could only fail.
pub fn preflight() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err(
            "WireGuard tunnels are for OmniMem on a Linux server. Here, Tailscale does the same job"
                .to_owned(),
        );
    }
    for program in ["ip", "wg"] {
        if find_program(program).is_none() {
            return Err(format!(
                "{program} is not installed (the iproute2 and wireguard-tools packages)"
            ));
        }
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    if !has_net_admin(&status) {
        return Err(
            "OmniMem isn't allowed to make a network interface (CAP_NET_ADMIN). \
             On a server, `sudo omnimem-tunnel --allow` grants its service that and nothing else"
                .to_owned(),
        );
    }
    Ok(())
}

/// What `wg show <iface> dump` says about one peer, less its preshared key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub public_key: String,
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
    pub peers: Vec<PeerStatus>,
}

impl Status {
    /// A peer shook hands recently enough that the tunnel carries traffic:
    /// WireGuard renews every two minutes, and gives up after three.
    pub fn connected(&self) -> bool {
        self.peers
            .iter()
            .any(|p| p.handshake_age.is_some_and(|age| age < 180))
    }
}

/// Parse `wg show <iface> dump`. Its first line holds the private key and
/// each peer's second field its preshared key: neither is kept.
pub fn parse_dump(interface: &str, dump: &str, now: u64) -> Status {
    let peers = dump
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            (f.len() >= 7).then(|| PeerStatus {
                public_key: f[0].to_owned(),
                endpoint: f[2].to_owned(),
                allowed_ips: f[3].to_owned(),
                handshake_age: f[4]
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|&t| t > 0)
                    .map(|t| now.saturating_sub(t)),
                rx: f[5].trim().parse().unwrap_or(0),
                tx: f[6].trim().parse().unwrap_or(0),
            })
        })
        .collect();
    Status {
        interface: interface.to_owned(),
        peers,
    }
}

/// What the panel shows of the tunnel: where it is, and how it's doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub interface: String,
    /// The address OmniMem answers on down the tunnel, once it does.
    pub listening: Option<String>,
    pub status: Option<Status>,
    /// Why the tunnel isn't up, when it isn't. OmniMem keeps trying.
    pub error: Option<String>,
}

/// One step of bringing a tunnel up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub program: &'static str,
    pub args: Vec<String>,
    /// Whether the config goes to its standard input.
    pub takes_config: bool,
}

fn step(program: &'static str, args: &[&str]) -> Step {
    Step {
        program,
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        takes_config: false,
    }
}

/// Everything after the interface exists, in order. `replace` throughout,
/// so taking over an interface a killed OmniMem left behind works too.
pub fn configure_steps(iface: &str, parsed: &Parsed) -> Vec<Step> {
    let mut steps = vec![Step {
        takes_config: true,
        ..step("wg", &["setconf", iface, "/dev/stdin"])
    }];
    for address in &parsed.addresses {
        steps.push(step(
            "ip",
            &["address", "replace", &address.to_string(), "dev", iface],
        ));
    }
    if let Some(mtu) = parsed.mtu {
        steps.push(step(
            "ip",
            &["link", "set", "dev", iface, "mtu", &mtu.to_string()],
        ));
    }
    steps.push(step("ip", &["link", "set", "dev", iface, "up"]));
    for route in parsed.routes() {
        steps.push(step(
            "ip",
            &["route", "replace", &route.to_string(), "dev", iface],
        ));
    }
    steps
}

/// A tunnel that is up. Dropping it takes the interface away again.
pub struct Tunnel {
    iface: String,
    address: IpAddr,
    runner: Arc<dyn Runner>,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tunnel")
            .field("iface", &self.iface)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// Read and check a config file: its owner's alone, and a config. The
/// interface is named after the file, as `wg-quick` would.
pub fn load(conf: &Path) -> Result<(String, Parsed), String> {
    let shown = conf.display();
    let meta = std::fs::metadata(conf).map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{shown} can be read by others (mode {mode:o}) and holds a private key: chmod 600 it"
            ));
        }
    }
    let raw = std::fs::read_to_string(conf).map_err(|e| format!("{shown}: {e}"))?;
    let parsed = parse(&raw).map_err(|e| format!("{shown}: {e}"))?;
    let stem = conf
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    Ok((iface_name(stem)?, parsed))
}

impl Tunnel {
    pub fn iface(&self) -> &str {
        &self.iface
    }

    /// The address OmniMem listens on to be reached down the tunnel.
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// Bring the tunnel in `conf` up. It returns once the interface is
    /// there with its address, which is at once; whether the server has
    /// shaken hands yet is what [`Tunnel::status`] says.
    pub fn start(conf: &Path, runner: Arc<dyn Runner>) -> Result<Tunnel, String> {
        let (iface, parsed) = load(conf)?;
        Self::up(&iface, &parsed, runner)
    }

    /// [`Tunnel::start`] for a config already read.
    pub fn up(iface: &str, parsed: &Parsed, runner: Arc<dyn Runner>) -> Result<Tunnel, String> {
        let added = run(
            &*runner,
            "ip",
            &["link", "add", "dev", iface, "type", "wireguard"],
            None,
        );
        if let Err(problem) = added {
            // An OmniMem that was killed leaves its interface behind. One
            // that `wg` knows is WireGuard's, and is taken over; anything
            // else by that name is somebody else's and is left alone.
            let ours = runner
                .run("wg", &["show", iface, "public-key"], None)
                .is_ok_and(|out| out.ok);
            if !ours {
                return Err(problem);
            }
        }
        // From here the interface is ours to take away on any failure.
        let tunnel = Tunnel {
            iface: iface.to_owned(),
            address: parsed.address(),
            runner,
        };
        let config = parsed.setconf();
        for step in configure_steps(iface, parsed) {
            let args: Vec<&str> = step.args.iter().map(String::as_str).collect();
            let input = step.takes_config.then_some(config.as_str());
            run(&*tunnel.runner, step.program, &args, input)?;
        }
        Ok(tunnel)
    }

    /// `wg show <iface> dump`, parsed. Never includes a key of ours.
    pub fn status(&self) -> Result<Status, String> {
        let out = run(&*self.runner, "wg", &["show", &self.iface, "dump"], None)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Ok(parse_dump(&self.iface, &out.stdout, now))
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self
            .runner
            .run("ip", &["link", "del", "dev", &self.iface], None);
    }
}

/// Run a command that has to work. The error names the command and what it
/// said, and never its input.
fn run(
    runner: &dyn Runner,
    program: &str,
    args: &[&str],
    input: Option<&str>,
) -> Result<CmdOutput, String> {
    let out = runner.run(program, args, input)?;
    if out.ok {
        Ok(out)
    } else {
        Err(format!(
            "`{program} {}` failed: {}",
            args.join(" "),
            out.stderr.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    // Base64 of 32 made-up bytes each. Never real keys.
    const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    const PEER_KEY: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";

    fn config(address: &str, allowed: &str) -> String {
        format!(
            "[Interface]\nPrivateKey = {KEY}\nAddress = {address}\n\n\
             [Peer]\nPublicKey = {PEER_KEY}\nEndpoint = wg.example.com:51820\nAllowedIPs = {allowed}\n"
        )
    }

    #[test]
    fn a_config_parses_with_comments_and_what_wg_quick_alone_would_act_on() {
        let raw = format!(
            "# from the server\n{}PersistentKeepalive = 15 # seconds\n\n[Interface]\nMTU = 1380\nListenPort = 51821\nDNS = 1.1.1.1\nPostUp = touch /tmp/owned\npostup = again\n",
            config("10.66.66.2/24, fd66::2/64", "10.66.66.0/24")
        );
        let parsed = parse(&raw).unwrap();
        assert_eq!(parsed.address(), "10.66.66.2".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.addresses.len(), 2);
        assert_eq!((parsed.mtu, parsed.listen_port), (Some(1380), Some(51821)));
        assert_eq!(parsed.peers[0].persistent_keepalive, Some(15));
        assert_eq!(parsed.ignored, ["DNS", "PostUp"], "named, and never run");
    }

    #[test]
    fn what_is_wrong_is_said_without_quoting_the_config() {
        let wrong = |raw: &str, needle: &str| {
            let problem = parse(raw).unwrap_err();
            assert!(problem.contains(needle), "{needle:?} not in {problem:?}");
            assert!(!problem.contains(KEY), "{problem}");
        };
        let good = config("10.66.66.2/24", "10.66.66.0/24");
        wrong(
            "[Interface]\nAddress = 10.0.0.2/32\n",
            "no [Interface] PrivateKey",
        );
        wrong(&good.replace(KEY, "short"), "PrivateKey is not");
        wrong(
            &good.replace("10.66.66.2/24", "10.66.66.2/99"),
            "line 3: Address",
        );
        wrong(
            &good.replace("Address = 10.66.66.2/24\n", ""),
            "no [Interface] Address",
        );
        wrong(
            &format!("[Interface]\nPrivateKey = {KEY}\nAddress = 10.0.0.2\n"),
            "no [Peer]",
        );
        wrong(&good.replace(PEER_KEY, "nope"), "PublicKey is not");
        wrong(
            &good.replace("wg.example.com:51820", "wg.example.com"),
            "host:port",
        );
        wrong(
            &good.replace("wg.example.com:51820", "a b:51820"),
            "host:port",
        );
        wrong(
            &good.replace("AllowedIPs = 10.66.66.0/24\n", ""),
            "no AllowedIPs",
        );
        wrong(
            &good.replace("10.66.66.0/24", "everything"),
            "line 8: AllowedIPs",
        );
        wrong(
            &format!("{good}PresharedKey = tooshort\n"),
            "PresharedKey is not",
        );
        wrong(
            &format!("{good}PersistentKeepalive = often\n"),
            "PersistentKeepalive",
        );
        wrong(
            &format!("{good}Colour = green\n"),
            "Colour is not a [Peer] setting",
        );
        wrong(&format!("{good}[Interface]\nMTU = 12\n"), "MTU");
        wrong(&format!("{good}[Route]\n"), "a section other than");
        wrong(&format!("PrivateKey = {KEY}\n"), "before [Interface]");
        wrong("not a config at all", "not `Key = Value`");
    }

    #[test]
    fn neither_key_can_be_printed_by_accident() {
        let parsed = parse(&format!(
            "{}PresharedKey = {KEY}\n",
            config("10.66.66.2/24", "10.66.66.0/24")
        ))
        .unwrap();
        let shown = format!("{parsed:?}");
        assert!(!shown.contains(KEY), "{shown}");
        assert!(shown.contains("wg.example.com:51820"), "{shown}");
    }

    #[test]
    fn the_config_for_wg_holds_the_keys_and_peers_and_a_keepalive_by_default() {
        let parsed = parse(&config("10.66.66.2/24", "10.66.66.7/24, 0.0.0.0/0")).unwrap();
        assert_eq!(
            parsed.setconf(),
            format!(
                "[Interface]\nPrivateKey = {KEY}\n\n[Peer]\nPublicKey = {PEER_KEY}\n\
                 Endpoint = wg.example.com:51820\nAllowedIPs = 10.66.66.7/24, 0.0.0.0/0\n\
                 PersistentKeepalive = 25\n"
            )
        );
    }

    #[test]
    fn routes_are_the_peers_networks_and_never_a_default_route() {
        let routes = |address: &str, allowed: &str| -> Vec<String> {
            parse(&config(address, allowed))
                .unwrap()
                .routes()
                .iter()
                .map(Cidr::to_string)
                .collect()
        };
        // Host bits are cleared, as `ip route` wants them.
        assert_eq!(routes("10.66.66.2/32", "10.66.66.1/24"), ["10.66.66.0/24"]);
        // The address's own network is already routed by having it.
        assert!(routes("10.66.66.2/24", "10.66.66.0/24").is_empty());
        assert_eq!(
            routes(
                "10.66.66.2/24",
                "0.0.0.0/0, ::/0, 10.9.0.0/16, 10.9.0.0/16, fd00::1/64"
            ),
            ["10.9.0.0/16", "fd00::/64"]
        );

        let everything = parse(&config("10.66.66.2/32", "0.0.0.0/0")).unwrap();
        assert!(everything.skips_a_default_route());
        assert!(
            !everything.can_answer_the_peer(),
            "no way back to the proxy"
        );
        assert!(
            parse(&config("10.66.66.2/24", "0.0.0.0/0"))
                .unwrap()
                .can_answer_the_peer()
        );
        assert!(
            parse(&config("10.66.66.2/32", "10.66.66.1/32"))
                .unwrap()
                .can_answer_the_peer()
        );
    }

    #[test]
    fn interface_names_follow_ifnamsiz() {
        assert_eq!(iface_name("omnimem").unwrap(), "omnimem");
        assert!(iface_name("wg0").is_ok());
        for bad in ["", "0wg", "has-dash", "sixteen_letters_"] {
            assert!(iface_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_dump_is_read_without_either_key_and_ages_the_handshake() {
        let dump = "PRIVATELEAK\tpub\t51820\toff\n\
                    peer1\tPSKLEAK\t192.0.2.1:51820\t10.66.66.0/24\t1799999900\t1024\t2048\t25\n\
                    peer2\t(none)\t(none)\t10.9.0.0/16\t0\t0\t0\toff\n";
        let status = parse_dump("omnimem", dump, 1_800_000_000);
        assert_eq!(status.peers.len(), 2);
        assert_eq!(status.peers[0].handshake_age, Some(100));
        assert_eq!((status.peers[0].rx, status.peers[0].tx), (1024, 2048));
        assert_eq!(status.peers[1].handshake_age, None);
        assert!(status.connected());
        let shown = format!("{status:?}");
        assert!(
            !shown.contains("PRIVATELEAK") && !shown.contains("PSKLEAK"),
            "{shown}"
        );
        assert!(
            !parse_dump("omnimem", dump, 1_800_000_500).connected(),
            "gone quiet"
        );
    }

    #[test]
    fn the_capability_is_read_from_the_process_status() {
        assert!(has_net_admin("Name:\tomnimem\nCapEff:\t0000000000001000\n"));
        assert!(has_net_admin("CapEff:\t000001ffffffffff\n"));
        assert!(!has_net_admin("CapEff:\t0000000000000400\n"), "bind only");
        assert!(!has_net_admin("Name:\tomnimem\n"));
    }

    /// Records every call, and what went to its input; fails the calls
    /// whose command line starts with one of `failing`.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(String, Option<String>)>>,
        failing: Vec<&'static str>,
    }

    impl Fake {
        fn lines(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.0.clone())
                .collect()
        }
    }

    impl Runner for Fake {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            input: Option<&str>,
        ) -> Result<CmdOutput, String> {
            let line = format!("{program} {}", args.join(" "));
            let ok = !self.failing.iter().any(|f| line.starts_with(f));
            self.calls
                .lock()
                .unwrap()
                .push((line, input.map(str::to_owned)));
            Ok(CmdOutput {
                ok,
                stdout: String::new(),
                stderr: if ok {
                    String::new()
                } else {
                    "RTNETLINK answers: no".into()
                },
            })
        }
    }

    #[test]
    fn a_tunnel_comes_up_step_by_step_and_goes_when_dropped() {
        let parsed = parse(&format!(
            "{}[Interface]\nMTU = 1380\n",
            config("10.66.66.2/32", "10.66.66.0/24, 0.0.0.0/0")
        ))
        .unwrap();
        let fake = Arc::new(Fake::default());
        let tunnel = Tunnel::up("omnimem", &parsed, fake.clone()).unwrap();
        assert_eq!(tunnel.address(), "10.66.66.2".parse::<IpAddr>().unwrap());
        assert_eq!(
            fake.lines(),
            [
                "ip link add dev omnimem type wireguard",
                "wg setconf omnimem /dev/stdin",
                "ip address replace 10.66.66.2/32 dev omnimem",
                "ip link set dev omnimem mtu 1380",
                "ip link set dev omnimem up",
                "ip route replace 10.66.66.0/24 dev omnimem",
            ]
        );
        // The key went to wg's input and appears in no argument.
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls[1].1.as_deref(), Some(parsed.setconf().as_str()));
        assert!(calls.iter().all(|(line, _)| !line.contains(KEY)));
        assert!(calls.iter().filter(|c| c.1.is_some()).count() == 1);
        drop(tunnel);
        assert_eq!(fake.lines().last().unwrap(), "ip link del dev omnimem");
    }

    #[test]
    fn an_interface_a_killed_omnimem_left_is_taken_over() {
        let parsed = parse(&config("10.66.66.2/24", "10.66.66.0/24")).unwrap();
        let fake = Arc::new(Fake {
            failing: vec!["ip link add"],
            ..Fake::default()
        });
        let tunnel = Tunnel::up("omnimem", &parsed, fake.clone()).unwrap();
        assert_eq!(fake.lines()[1], "wg show omnimem public-key");
        assert_eq!(fake.lines()[2], "wg setconf omnimem /dev/stdin");
        drop(tunnel);
    }

    #[test]
    fn somebody_elses_interface_of_that_name_is_left_alone() {
        let parsed = parse(&config("10.66.66.2/24", "10.66.66.0/24")).unwrap();
        let fake = Arc::new(Fake {
            failing: vec!["ip link add", "wg show"],
            ..Fake::default()
        });
        let problem = Tunnel::up("eth0", &parsed, fake.clone()).unwrap_err();
        assert!(problem.contains("ip link add dev eth0"), "{problem}");
        assert_eq!(fake.lines().len(), 2, "nothing configured, nothing deleted");
    }

    #[test]
    fn a_step_that_fails_takes_the_interface_away_again() {
        let parsed = parse(&config("10.66.66.2/24", "10.66.66.0/24")).unwrap();
        let fake = Arc::new(Fake {
            failing: vec!["ip address"],
            ..Fake::default()
        });
        let problem = Tunnel::up("omnimem", &parsed, fake.clone()).unwrap_err();
        assert!(problem.contains("RTNETLINK answers: no"), "{problem}");
        assert!(!problem.contains(KEY));
        assert_eq!(fake.lines().last().unwrap(), "ip link del dev omnimem");
    }

    #[cfg(unix)]
    #[test]
    fn a_config_file_others_can_read_is_refused_before_anything_runs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("omnimem-wireguard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("omnimem.conf");
        std::fs::write(&conf, config("10.66.66.2/24", "10.66.66.0/24")).unwrap();
        let fake = Arc::new(Fake::default());

        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o640)).unwrap();
        let problem = Tunnel::start(&conf, fake.clone()).unwrap_err();
        assert!(problem.contains("chmod 600"), "{problem}");
        assert!(fake.lines().is_empty());

        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();
        let tunnel = Tunnel::start(&conf, fake.clone()).unwrap();
        assert_eq!(tunnel.iface(), "omnimem", "named after the file");
        drop(tunnel);

        let missing = Tunnel::start(&dir.join("gone.conf"), fake).unwrap_err();
        assert!(missing.contains("gone.conf"), "{missing}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
