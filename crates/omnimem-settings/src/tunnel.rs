//! `/tunnel`: the WireGuard tunnel page. Pasting a wg-quick config here
//! writes it to `<data folder>/wireguard/<interface>.conf` (mode 0600,
//! because it holds a private key) and points `WIREGUARD_CONFIG_FILE` at
//! it in the settings file; OmniMem brings the tunnel up at the next start.
//! While it runs, the app fills the shared status cell and the page shows
//! the handshake and the traffic. The proxy in front (Traefik on the
//! WireGuard server) then forwards `*.tunnel.example` on 443 to this
//! machine's tunnel address, where OmniMem listens.

use std::path::PathBuf;

use axum::extract::{Form, State};
use axum::response::Response;
use serde_json::json;

use crate::PanelState;
use crate::pages::{see_other, starting};
use crate::render::{failure, page as render_page};

/// Where under the data folder tunnel configs live.
fn tunnel_dir(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("wireguard")
}

pub(crate) async fn page(State(state): State<PanelState>) -> Response {
    let Some(engine) = state.engine() else {
        return starting(&state);
    };
    let _ = engine;
    let configured = omnimem_wireguard::config_file_from_env();
    let status = state.tunnel_status().lock().ok().and_then(|c| c.clone());
    let data_dir = state.data_dir();
    let can_save = data_dir.is_some() && state.settings_path().is_some();
    render_page(
        state.templates(),
        "tunnel.html",
        context! {
            current_page => "tunnel",
            configured => configured.as_ref().map(|p| p.display().to_string()),
            status => status.map(|s| json!({
                "interface": s.interface,
                "listen_port": s.listen_port,
                "peers": s.peers.iter().map(|p| json!({
                    "endpoint": p.endpoint,
                    "allowed_ips": p.allowed_ips,
                    "handshake_age": p.handshake_age,
                    "rx": p.rx,
                    "tx": p.tx,
                })).collect::<Vec<_>>(),
            })),
            can_save => can_save,
            data_dir => data_dir.map(|d| d.display().to_string()),
        },
    )
}

#[derive(serde::Deserialize)]
pub(crate) struct TunnelForm {
    config: String,
    iface: Option<String>,
}

/// Save a pasted config. The file is written 0600 and `WIREGUARD_CONFIG_FILE`
/// is set in the settings file; both apply at the next start.
pub(crate) async fn save(
    State(state): State<PanelState>,
    Form(form): Form<TunnelForm>,
) -> Response {
    let Some(data_dir) = state.data_dir() else {
        return failure("the app has not said where its data folder is");
    };
    let Some(settings) = state.settings_path() else {
        return failure(
            "no settings file to set WIREGUARD_CONFIG_FILE in; set it in the environment instead",
        );
    };
    let parsed = match omnimem_wireguard::parse(&form.config) {
        Ok(p) => p,
        Err(e) => return failure(&format!("the config is not valid: {e}")),
    };
    let iface = match form
        .iface
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => match omnimem_wireguard::iface_name(name) {
            Ok(n) => n,
            Err(e) => return failure(&e),
        },
        None => "omnimem".to_owned(),
    };
    let dir = tunnel_dir(&data_dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return failure(&format!("could not create {}: {e}", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let conf = dir.join(format!("{iface}.conf"));
    if let Err(e) = write_private(&conf, &form.config) {
        return failure(&e);
    }
    match crate::configuration::set_file_setting(
        &settings,
        "WIREGUARD_CONFIG_FILE",
        &conf.display().to_string(),
    ) {
        Ok(_) => {}
        Err(e) => {
            let _ = std::fs::remove_file(&conf);
            return failure(&format!(
                "could not set WIREGUARD_CONFIG_FILE in {}: {e}",
                settings.display()
            ));
        }
    }
    let _ = parsed;
    see_other("/tunnel")
}

/// Remove the tunnel: the setting is commented out and the config file,
/// when it is the one the panel wrote, is deleted. The running tunnel (if
/// any) stops at the next start.
pub(crate) async fn remove(State(state): State<PanelState>) -> Response {
    let Some(settings) = state.settings_path() else {
        return failure("no settings file to unset WIREGUARD_CONFIG_FILE in");
    };
    if let Err(e) = crate::configuration::set_file_setting(&settings, "WIREGUARD_CONFIG_FILE", "") {
        return failure(&format!("could not unset WIREGUARD_CONFIG_FILE: {e}"));
    }
    if let (Some(data_dir), Some(conf)) =
        (state.data_dir(), omnimem_wireguard::config_file_from_env())
    {
        let ours = tunnel_dir(&data_dir);
        if conf.starts_with(&ours) {
            let _ = std::fs::remove_file(&conf);
        }
    }
    see_other("/tunnel")
}

fn write_private(path: &std::path::Path, contents: &str) -> Result<(), String> {
    std::fs::write(path, contents).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tunnel_dir_is_under_the_data_folder() {
        assert_eq!(
            tunnel_dir(std::path::Path::new("/var/lib/omnimem")),
            PathBuf::from("/var/lib/omnimem/wireguard")
        );
    }
}
