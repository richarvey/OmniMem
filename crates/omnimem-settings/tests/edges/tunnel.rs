//! `/tunnel`: what the page says of a tunnel that is up, waiting or down,
//! and that a config is only saved where it could come up. Saving needs a
//! Linux server allowed to make an interface, which a test run isn't, so
//! the write itself is checked where it lives; here it is the refusals,
//! the removal and the page.

use std::sync::{Arc, Mutex};

use omnimem_wireguard::{PeerStatus, Report, Status};

use crate::support::{Scratch, get, panel, post, scratch, text};

// Base64 of made-up bytes, never real keys.
const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const PEER: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";

fn config(address: &str, allowed: &str) -> String {
    format!(
        "[Interface]\nPrivateKey = {KEY}\nAddress = {address}\nPostUp = touch /tmp/x\n\n\
         [Peer]\nPublicKey = {PEER}\nEndpoint = wg.example.com:51820\nAllowedIPs = {allowed}\n"
    )
}

fn with_settings() -> (omnimem_settings::Panel, Scratch, std::path::PathBuf) {
    let (panel, _engine) = panel();
    let scratch = scratch("tunnel");
    let settings = scratch.0.join("omnimem.env");
    std::fs::write(&settings, "MCP_PORT=8765\n").unwrap();
    panel.set_settings_path(settings.clone());
    panel.set_data_dir(scratch.0.clone());
    (panel, scratch, settings)
}

fn location(response: &axum::http::Response<Vec<u8>>) -> String {
    let raw = response.headers()["location"].to_str().unwrap().as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hex = std::str::from_utf8(&raw[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn form(config: &str) -> String {
    let mut out = String::from("config=");
    for b in config.replace('\n', "\r\n").bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn report(error: Option<&str>, handshake_age: Option<u64>) -> Report {
    Report {
        interface: "omnimem".into(),
        listening: error.is_none().then(|| "10.66.66.2:8765".to_owned()),
        status: error.is_none().then(|| Status {
            interface: "omnimem".into(),
            peers: vec![PeerStatus {
                public_key: PEER.into(),
                endpoint: "192.0.2.1:51820".into(),
                allowed_ips: "10.66.66.0/24".into(),
                handshake_age,
                rx: 1024,
                tx: 2048,
            }],
        }),
        error: error.map(str::to_owned),
    }
}

#[tokio::test]
async fn a_config_that_cant_work_is_refused_with_the_reason_and_nothing_is_written() {
    let (panel, scratch, settings) = with_settings();
    for (config, reason) in [
        (
            "[Interface]\nAddress = 10.0.0.2/24\n".to_owned(),
            "no [Interface] PrivateKey",
        ),
        (config("10.66.66.2/32", "0.0.0.0/0"), "find their way back"),
        // One that would work is still refused where it couldn't come up:
        // nothing authenticates callers, in a test run or anywhere.
        (config("10.66.66.2/24", "10.66.66.0/24"), "access token"),
    ] {
        let response = post(&panel, "/tunnel", &form(&config)).await;
        assert!(response.status().is_redirection(), "{}", response.status());
        let to = location(&response);
        assert!(to.starts_with("/admin/tunnel?error="), "{to}");
        assert!(to.contains(reason), "{reason:?} not in {to}");
        assert!(!to.contains("MDEy"), "no key in a URL: {to}");
    }
    assert!(!scratch.0.join("wireguard").exists());
    let after = std::fs::read_to_string(&settings).unwrap();
    assert!(!after.contains("WIREGUARD_CONFIG_FILE"), "{after}");
}

#[tokio::test]
async fn removing_unsets_the_setting_and_deletes_only_the_file_the_page_wrote() {
    let (panel, scratch, settings) = with_settings();
    let ours = scratch.0.join("wireguard/omnimem.conf");
    let theirs = scratch.0.join("by-hand.conf");
    std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
    for conf in [&theirs, &ours] {
        std::fs::write(conf, config("10.66.66.2/24", "10.66.66.0/24")).unwrap();
        std::fs::write(
            &settings,
            format!("MCP_PORT=8765\nWIREGUARD_CONFIG_FILE={}\n", conf.display()),
        )
        .unwrap();
        let response = post(&panel, "/tunnel/remove", "").await;
        assert!(location(&response).contains("message=Removed"));
        let left = omnimem_core::env::parse_settings(&std::fs::read_to_string(&settings).unwrap());
        assert!(
            left.get("WIREGUARD_CONFIG_FILE")
                .is_none_or(String::is_empty),
            "{left:?}"
        );
        assert_eq!(left.get("MCP_PORT").map(String::as_str), Some("8765"));
    }
    assert!(!ours.exists());
    assert!(
        theirs.exists(),
        "a file put there by hand is not the page's to delete"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_page_describes_a_saved_config_without_its_keys() {
    use std::os::unix::fs::PermissionsExt;
    let (panel, scratch, settings) = with_settings();
    let conf = scratch.0.join("wireguard/omnimem.conf");
    std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
    std::fs::write(&conf, config("10.66.66.2/32", "10.66.66.0/24, 0.0.0.0/0")).unwrap();
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        &settings,
        format!("WIREGUARD_CONFIG_FILE={}\n", conf.display()),
    )
    .unwrap();

    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("No tunnel is running"), "{page}");
    assert!(page.contains("applies at the next start"), "{page}");
    assert!(
        page.contains("10.66.66.2/32") && page.contains("wg.example.com:51820"),
        "{page}"
    );
    assert!(
        page.contains("<dt>Routing</dt><dd class=\"mono\">10.66.66.0/24</dd>"),
        "{page}"
    );
    assert!(
        page.contains("doesn&#x27;t send this machine&#x27;s own traffic")
            || page.contains("own traffic"),
        "{page}"
    );
    assert!(page.contains("never run: PostUp"), "{page}");
    assert!(
        !page.contains(KEY) && !page.contains(PEER),
        "no key on the page"
    );

    // One that others can read is said to be, not read.
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o644)).unwrap();
    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("chmod 600"), "{page}");
}

#[tokio::test]
async fn the_page_says_how_a_running_tunnel_is_doing() {
    let (panel, _scratch, _settings) = with_settings();
    let cell = Arc::new(Mutex::new(Some(report(None, Some(40)))));
    panel.set_tunnel_status(cell.clone());

    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains(r#"<span class="indicator ok">Connected</span>"#),
        "{page}"
    );
    assert!(page.contains("http://10.66.66.2:8765"), "{page}");
    assert!(
        page.contains("192.0.2.1:51820") && page.contains("40 s ago"),
        "{page}"
    );
    let dashboard = text(&get(&panel, "/").await);
    assert!(dashboard.contains("connected, answering on"), "{dashboard}");

    *cell.lock().unwrap() = Some(report(None, None));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains("shaken hands yet") && page.contains("never"),
        "{page}"
    );

    *cell.lock().unwrap() = Some(report(
        Some("`ip link add dev omnimem type wireguard` failed: Operation not permitted"),
        None,
    ));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains("keeps trying") && page.contains("Operation not permitted"),
        "{page}"
    );
    let dashboard = text(&get(&panel, "/").await);
    assert!(
        dashboard.contains("down, and being tried again"),
        "{dashboard}"
    );
}

#[tokio::test]
async fn without_a_tunnel_the_dashboard_says_nothing_and_the_page_says_why_it_cant_add_one() {
    let (panel, _engine) = panel();
    let dashboard = text(&get(&panel, "/").await);
    assert!(
        !dashboard.contains("WireGuard"),
        "no card for a feature not in use"
    );
    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("No tunnel is running"), "{page}");
    assert!(page.contains("no settings file"), "{page}");
    assert!(!page.contains("Save tunnel config"), "{page}");
}

#[tokio::test]
async fn a_token_saved_since_the_start_counts_and_half_made_oauth_does_not() {
    let (panel, _scratch, settings) = with_settings();
    let refusal = |settings_text: &str| {
        std::fs::write(&settings, settings_text).unwrap();
        let panel = &panel;
        async move {
            let response = post(
                panel,
                "/tunnel",
                &form(&config("10.66.66.2/24", "10.66.66.0/24")),
            )
            .await;
            location(&response)
        }
    };

    // A token in the settings file, saved on Configuration after this
    // process started: authentication is no longer what stops the save
    // (in a test run, the missing permission to make an interface does).
    let to = refusal("MCP_PORT=8765\nMCP_AUTH_TOKEN=saved-since-the-start\n").await;
    assert!(!to.contains("access token"), "{to}");
    assert!(!to.contains("saved-since"), "no token in a URL: {to}");

    // OAuth switched on without the rest would leave a server that won't
    // start, so it is no reason to take a tunnel.
    let to = refusal("OAUTH_ENABLED=true\nOAUTH_ADMIN_USER=admin\n").await;
    assert!(
        to.contains("OAuth is switched on without OAUTH_ADMIN_PASSWORD or OAUTH_BASE_URL"),
        "{to}"
    );
    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("OAuth is switched on without"), "{page}");

    // Complete, it counts, written any way OmniMem reads as on.
    let to = refusal(
        "OAUTH_ENABLED=YES\nOAUTH_ADMIN_USER=admin\nOAUTH_ADMIN_PASSWORD=pw\n\
         OAUTH_BASE_URL=https://mcp.example.com\n",
    )
    .await;
    assert!(
        !to.contains("OAuth") && !to.contains("access token"),
        "{to}"
    );
}
