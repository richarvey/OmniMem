//! `/tunnel`: the WireGuard tunnel page — saving a pasted config writes a
//! 0600 file under the data folder and sets WIREGUARD_CONFIG_FILE, a bad
//! config is refused without writing anything, and removing unsets the
//! setting and deletes the file the panel wrote.

use crate::support::{get, panel, post, scratch, text};

const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const PEER: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";

fn valid_config() -> String {
    format!(
        "[Interface]\nPrivateKey = {KEY}\nAddress = 10.66.66.2/32\n\n[Peer]\nPublicKey = {PEER}\nEndpoint = wg.example.com:51820\nAllowedIPs = 0.0.0.0/0\n"
    )
}

fn panel_with_dirs() -> (
    omnimem_settings::Panel,
    std::sync::Arc<omnimem_engine::Engine>,
    crate::support::Scratch,
    std::path::PathBuf,
) {
    let (panel, engine) = panel();
    let scratch = scratch("tunnel");
    let settings = scratch.0.join("omnimem.env");
    std::fs::write(&settings, "MCP_PORT=8765\n").unwrap();
    panel.set_settings_path(settings.clone());
    panel.set_data_dir(scratch.0.clone());
    (panel, engine, scratch, settings)
}

#[tokio::test]
async fn saving_a_config_writes_a_private_file_and_sets_the_setting() {
    let (panel, _engine, scratch, settings) = panel_with_dirs();
    let body = format!("config={}&iface=omnimem", urlencode(&valid_config()));
    let response = post(&panel, "/tunnel", &body).await;
    assert!(response.status().is_redirection(), "{}", response.status());

    let conf = scratch.0.join("wireguard/omnimem.conf");
    let written = std::fs::read_to_string(&conf).unwrap();
    assert_eq!(written, valid_config());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777,
            0o600,
            "the config holds a private key"
        );
    }
    let settings = std::fs::read_to_string(&settings).unwrap();
    assert!(
        settings.contains(&format!("WIREGUARD_CONFIG_FILE={}", conf.display())),
        "{settings}"
    );
}

#[tokio::test]
async fn an_invalid_config_is_refused_and_nothing_is_written() {
    let (panel, _engine, scratch, settings) = panel_with_dirs();
    let body = format!(
        "config={}",
        urlencode("[Interface]\nAddress = 10.0.0.2/32\n")
    );
    let response = post(&panel, "/tunnel", &body).await;
    assert_eq!(response.status(), 500, "{}", text(&response));
    assert!(
        text(&response).contains("PrivateKey"),
        "{}",
        text(&response)
    );
    assert!(!scratch.0.join("wireguard").exists());
    assert!(
        !std::fs::read_to_string(&settings)
            .unwrap()
            .contains("WIREGUARD_CONFIG_FILE")
    );
}

#[tokio::test]
async fn a_bad_interface_name_is_refused() {
    let (panel, _engine, _scratch, _settings) = panel_with_dirs();
    let body = format!("config={}&iface=has-dash", urlencode(&valid_config()));
    let response = post(&panel, "/tunnel", &body).await;
    assert_eq!(response.status(), 500);
    assert!(
        text(&response).contains("interface name"),
        "{}",
        text(&response)
    );
}

#[tokio::test]
async fn removing_unsets_the_setting_and_deletes_the_file_the_panel_wrote() {
    let (panel, _engine, scratch, settings) = panel_with_dirs();
    let body = format!("config={}", urlencode(&valid_config()));
    post(&panel, "/tunnel", &body).await;
    let conf = scratch.0.join("wireguard/omnimem.conf");
    assert!(conf.is_file());

    // The setting is what the process would read; point the env at it so
    // remove() sees the file as ours. Set and cleared around the await.
    {
        let _env = env_lock();
        unsafe { std::env::set_var("WIREGUARD_CONFIG_FILE", &conf) };
    }
    let response = post(&panel, "/tunnel/remove", "").await;
    {
        let _env = env_lock();
        unsafe { std::env::remove_var("WIREGUARD_CONFIG_FILE") };
    }
    assert!(response.status().is_redirection());
    assert!(!conf.exists(), "the panel's own config file is deleted");
    let parsed = omnimem_core::env::parse_settings(&std::fs::read_to_string(&settings).unwrap());
    assert!(
        parsed
            .get("WIREGUARD_CONFIG_FILE")
            .is_none_or(|v| v.is_empty()),
        "the setting is empty, which reads as unset: {parsed:?}"
    );
}

#[tokio::test]
async fn the_page_shows_the_running_tunnel_and_a_form_to_replace_it() {
    let (panel, _engine, scratch, _settings) = panel_with_dirs();
    panel.set_tunnel_status(std::sync::Arc::new(std::sync::Mutex::new(Some(
        omnimem_wireguard::parse_dump(
            "omnimem",
            "omnimem\tDUMPPRIVATEKEYLEAK\tpub\t51820\toff\npeer\t(none)\twg.example.com:51820\t0.0.0.0/0\t1800000000\t1024\t2048\t25\n",
            1_800_000_100,
        ),
    ))));
    let response = get(&panel, "/tunnel").await;
    assert_eq!(response.status(), 200, "{}", text(&response));
    let page = text(&response);
    assert!(page.contains("omnimem"), "{page}");
    assert!(page.contains("wg.example.com:51820"), "{page}");
    assert!(page.contains("100s ago"), "{page}");
    assert!(page.contains("Save tunnel config"), "{page}");
    assert!(
        !page.contains("DUMPPRIVATEKEYLEAK"),
        "the dump's private key must not render"
    );
    let _ = scratch;
}

#[tokio::test]
async fn without_a_data_folder_the_page_says_so_and_offers_no_form() {
    let (panel, _engine) = panel();
    let response = get(&panel, "/tunnel").await;
    assert_eq!(response.status(), 200);
    let page = text(&response);
    assert!(page.contains("No tunnel is configured"), "{page}");
    assert!(!page.contains("Save tunnel config"), "{page}");
}

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Percent-encode a form value, enough for the config's characters.
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
