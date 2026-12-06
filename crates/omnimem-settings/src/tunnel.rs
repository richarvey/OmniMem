//! `/tunnel`: the WireGuard tunnel a proxy on your own server reaches
//! OmniMem down. A config pasted here is checked, written to
//! `<data folder>/wireguard/omnimem.conf` (its owner's alone, since it holds
//! a private key) and named by `WIREGUARD_CONFIG_FILE` in the settings file,
//! for the next start. While OmniMem runs, the app says how the tunnel is
//! doing and the page shows it.
//!
//! A config is only taken when this OmniMem could bring it up and something
//! authenticates callers, so saving one can't leave a server that won't
//! start. The page never shows a key: what it shows of a saved config is
//! addresses, the endpoint and the networks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::extract::{Form, Query, State};
use axum::response::Response;
use omnimem_core::flag::OAUTH_ENABLED;
use omnimem_wireguard::{DEFAULT_INTERFACE, Parsed};
use serde_json::{Value, json};

use crate::PanelState;
use crate::configuration::{file_setting, set_file_setting, write_private_file};
use crate::pages::{quote, see_other, starting};
use crate::render::page as render;

const SETTING: &str = "WIREGUARD_CONFIG_FILE";

/// The config file the panel writes.
fn panel_conf(data_dir: &Path) -> PathBuf {
    data_dir
        .join("wireguard")
        .join(format!("{DEFAULT_INTERFACE}.conf"))
}

/// The file the next start will use: what the settings file says, or what
/// this process was started with (the environment, on a server set up by hand).
fn saved_conf(state: &PanelState) -> Option<PathBuf> {
    state
        .settings_path()
        .and_then(|settings| file_setting(&settings, SETTING))
        .map(PathBuf::from)
        .or_else(omnimem_wireguard::config_file_from_env)
}

/// Why a config that parses still shouldn't be saved, or what to say about
/// one that should.
fn review(parsed: &Parsed) -> Result<Vec<String>, String> {
    if !parsed.can_answer_the_peer() {
        return Err(
            "Replies couldn't find their way back down this tunnel: the Address is a single host \
             and AllowedIPs is only a default route, which OmniMem never installs. Give the \
             Address its network (10.66.66.2/24) or put the server's tunnel network in AllowedIPs"
                .to_owned(),
        );
    }
    let mut notes = Vec::new();
    if parsed.skips_a_default_route() {
        notes.push(
            "AllowedIPs includes a default route. OmniMem accepts traffic from the peer but \
             doesn't send this machine's own traffic down the tunnel."
                .to_owned(),
        );
    }
    if !parsed.ignored.is_empty() {
        notes.push(format!(
            "Not used, and never run: {}.",
            parsed.ignored.join(", ")
        ));
    }
    Ok(notes)
}

/// A setting as the next start will read it: the environment's value when
/// the process has one (it wins, as in `omnimem_core::env`), otherwise what
/// the keychain or the settings file holds now, so an edit made on the
/// Configuration page since this start counts.
fn at_next_start(state: &PanelState, name: &str) -> Option<String> {
    use omnimem_core::env::{Source, source, var};
    let value = if source(name) == Source::Environment || state.settings_path().is_none() {
        var(name)
    } else {
        state
            .secret_store()
            .and_then(|secrets| secrets.get(name).ok().flatten())
            .or_else(|| {
                state
                    .settings_path()
                    .and_then(|path| file_setting(&path, name))
            })
    };
    value.filter(|v| !v.trim().is_empty())
}

/// Whether anything will authenticate callers at the next start, and if
/// not, what to say. OAuth counts only when it is complete: switched on
/// without its user, password or base URL, OmniMem refuses to start.
fn authenticated(state: &PanelState) -> Result<(), String> {
    // Read untrimmed, as this page always has; the server trims.
    let oauth =
        at_next_start(state, OAUTH_ENABLED.name).is_some_and(|v| OAUTH_ENABLED.words.reads_on(&v));
    if oauth {
        let missing: Vec<&str> = ["OAUTH_ADMIN_USER", "OAUTH_ADMIN_PASSWORD", "OAUTH_BASE_URL"]
            .into_iter()
            .filter(|name| at_next_start(state, name).is_none())
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "OAuth is switched on without {}, so OmniMem wouldn't start: finish it on the \
                 Configuration page first.",
                missing.join(" or ")
            ));
        }
        return Ok(());
    }
    if at_next_start(state, "MCP_AUTH_TOKEN").is_some() {
        return Ok(());
    }
    Err(
        "Set an access token or turn on OAuth first, on the Configuration page: a tunnel is a \
         way in from another machine."
            .to_owned(),
    )
}

fn describe(parsed: &Parsed) -> Value {
    let list = |items: Vec<String>| items.join(", ");
    json!({
        "addresses": list(parsed.addresses.iter().map(ToString::to_string).collect()),
        "endpoints": list(parsed.peers.iter().map(|p| p.endpoint.clone()).collect()),
        "routes": list(parsed.routes().iter().map(ToString::to_string).collect()),
        "notes": review(parsed).unwrap_or_else(|problem| vec![problem]),
    })
}

fn running(state: &PanelState) -> Option<omnimem_wireguard::Report> {
    state
        .tunnel_status()
        .lock()
        .ok()
        .and_then(|cell| cell.clone())
}

/// The dashboard's one line: nothing without a tunnel.
pub(crate) fn summary(state: &PanelState) -> Option<Value> {
    let report = running(state);
    let saved = saved_conf(state);
    if report.is_none() && saved.is_none() {
        return None;
    }
    Some(match report {
        Some(r) => json!({
            "interface": r.interface,
            "listening": r.listening,
            "connected": r.status.as_ref().is_some_and(omnimem_wireguard::Status::connected),
            "error": r.error,
        }),
        None => json!({ "interface": DEFAULT_INTERFACE }),
    })
}

pub(crate) async fn page(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if state.engine().is_none() {
        return starting(&state);
    }
    let saved = saved_conf(&state);
    let started_with = omnimem_wireguard::config_file_from_env();
    let config = saved
        .as_deref()
        .map(|conf| match omnimem_wireguard::load(conf) {
            Ok((_, parsed)) => describe(&parsed),
            Err(problem) => json!({ "problem": problem }),
        });
    let cannot = if state.data_dir().is_none() || state.settings_path().is_none() {
        Some("This OmniMem has no settings file for the panel to write to. Set WIREGUARD_CONFIG_FILE where its other settings are.".to_owned())
    } else if let Err(problem) = authenticated(&state) {
        Some(problem)
    } else {
        omnimem_wireguard::preflight().err()
    };
    let report = running(&state).map(|r| {
        json!({
            "interface": r.interface,
            "listening": r.listening,
            "error": r.error,
            "connected": r.status.as_ref().is_some_and(omnimem_wireguard::Status::connected),
            "peers": r.status.map(|s| s.peers.iter().map(|p| json!({
                "endpoint": p.endpoint,
                "allowed_ips": p.allowed_ips,
                "handshake_age": p.handshake_age,
                "handshake": p.handshake_age.map(age_words),
                // WireGuard shakes hands again every two minutes while there
                // is traffic: one older than three is a peer that has gone.
                "stale": p.handshake_age.is_none_or(|age| age > 180),
                "rx": bytes_words(p.rx),
                "tx": bytes_words(p.tx),
            })).collect::<Vec<_>>()).unwrap_or_default(),
        })
    });
    // What OmniMem Cloud offers an enrolled instance, which a config of the
    // person's own takes the place of.
    let enrolled = crate::cloud_backups::enrolled(&state);
    let cloud = state
        .cloud_backups()
        .filter(|_| enrolled)
        .and_then(|cloud| cloud.tunnel())
        .map(|tunnel| {
            json!({
                "asks": tunnel.asks,
                "public_url": tunnel.public_url,
                "withdrawn": tunnel.withdrawn,
            })
        });
    render(
        state.templates(),
        "tunnel.html",
        context! {
            current_page => "tunnel",
            message => query.get("message"),
            error => query.get("error"),
            saved => saved.as_ref().map(|p| p.display().to_string()),
            restart_needed => saved != started_with,
            config,
            report,
            cannot,
            cloud,
        },
    )
}

/// How long ago a handshake was: `12 s ago`, `3 min ago`, `2 h ago`.
fn age_words(seconds: u64) -> String {
    match seconds {
        0..120 => format!("{seconds} s ago"),
        120..7200 => format!("{} min ago", seconds / 60),
        7200..172_800 => format!("{} h ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// A count of bytes for a person: `512 B`, `4.2 KB`, `18.0 MB`.
fn bytes_words(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[derive(serde::Deserialize)]
pub(crate) struct TunnelForm {
    config: String,
}

fn refused(problem: &str) -> Response {
    see_other(&format!("/tunnel?error={}", quote(problem)))
}

/// Save a pasted config for the next start.
pub(crate) async fn save(
    State(state): State<PanelState>,
    Form(form): Form<TunnelForm>,
) -> Response {
    let (Some(data_dir), Some(settings)) = (state.data_dir(), state.settings_path()) else {
        return refused("This OmniMem has no settings file for the panel to write to.");
    };
    // A browser sends a textarea with CRLF line ends.
    let config = form.config.replace("\r\n", "\n");
    let parsed = match omnimem_wireguard::parse(&config) {
        Ok(parsed) => parsed,
        Err(problem) => return refused(&format!("That isn't a config OmniMem can use: {problem}")),
    };
    if let Err(problem) = review(&parsed) {
        return refused(&problem);
    }
    // Neither of these would stop a save by hand, but from here it would
    // leave a tunnel that can't come up, or a server that won't start.
    if let Err(problem) = authenticated(&state) {
        return refused(&problem);
    }
    if let Err(problem) = omnimem_wireguard::preflight() {
        return refused(&problem);
    }
    let conf = panel_conf(&data_dir);
    let written = tokio::task::spawn_blocking({
        let conf = conf.clone();
        move || -> Result<(), String> {
            let dir = conf.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
            write_private_file(&conf, &config)?;
            set_file_setting(&settings, SETTING, &conf.display().to_string()).map(|_| ())
        }
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match written {
        Ok(()) => see_other(&format!(
            "/tunnel?message={}",
            quote("Saved. The tunnel comes up the next time OmniMem starts.")
        )),
        Err(problem) => refused(&problem),
    }
}

/// Take the tunnel out again: the setting is unset, and the config file is
/// deleted when it is the one this page wrote. A running tunnel goes at the
/// next start.
pub(crate) async fn remove(State(state): State<PanelState>) -> Response {
    let Some(settings) = state.settings_path() else {
        return refused("This OmniMem has no settings file for the panel to write to.");
    };
    let conf = file_setting(&settings, SETTING).map(PathBuf::from);
    if let Err(problem) = set_file_setting(&settings, SETTING, "") {
        return refused(&problem);
    }
    if let (Some(conf), Some(data_dir)) = (conf, state.data_dir())
        && conf == panel_conf(&data_dir)
    {
        let _ = std::fs::remove_file(&conf);
    }
    // The environment wins over the file, so a value set there (a systemd
    // override, or the shell that started OmniMem) is still in force.
    if omnimem_core::env::source(SETTING) == omnimem_core::env::Source::Environment {
        return see_other(&format!(
            "/tunnel?error={}",
            quote(
                "Removed from the settings file, but WIREGUARD_CONFIG_FILE is also set in \
                 OmniMem's environment (a systemd override, or the shell that started it), so \
                 the tunnel comes back at the next start until it is removed there too."
            )
        ));
    }
    see_other(&format!(
        "/tunnel?message={}",
        quote("Removed. The tunnel goes the next time OmniMem starts.")
    ))
}
