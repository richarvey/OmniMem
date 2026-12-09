//! `/tunnel`: what the page and the dashboard say of OmniMem Cloud's
//! tunnel while `cloudflared` starts, is connected or is down. The page
//! only shows: it has no form, and nothing to post to.

use std::sync::{Arc, Mutex};

use omnimem_settings::{TunnelReport, TunnelState};

use crate::support::{get, panel, post, text};

fn report(state: TunnelState, reason: Option<&str>) -> TunnelReport {
    TunnelReport {
        state,
        public_url: "https://brave-otter.tunnel.omnimem.cloud".into(),
        cloudflared: Some(
            "/var/lib/omnimem/cloudflared/2026.12.0/cloudflared (downloaded by OmniMem)".into(),
        ),
        reason: reason.map(str::to_owned),
    }
}

#[tokio::test]
async fn the_page_says_how_the_tunnel_is_doing_and_which_cloudflared_runs_it() {
    let (panel, _engine) = panel();
    let cell = Arc::new(Mutex::new(Some(report(TunnelState::Starting, None))));
    panel.set_tunnel_status(cell.clone());

    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains(r#"<span class="indicator warn">Starting</span>"#),
        "{page}"
    );
    assert!(
        page.contains("brave-otter.tunnel.omnimem.cloud/mcp"),
        "{page}"
    );
    assert!(page.contains("downloaded by OmniMem"), "{page}");
    assert!(text(&get(&panel, "/").await).contains("starting"));

    *cell.lock().unwrap() = Some(report(TunnelState::Connected, None));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains(r#"<span class="indicator ok">Connected</span>"#),
        "{page}"
    );
    let dashboard = text(&get(&panel, "/").await);
    assert!(
        dashboard.contains("OmniMem Cloud&#x27;s tunnel")
            || dashboard.contains("OmniMem Cloud's tunnel"),
        "{dashboard}"
    );
    assert!(dashboard.contains("connected."), "{dashboard}");

    *cell.lock().unwrap() = Some(report(
        TunnelState::Error,
        Some("cloudflared stopped (exit status: 1): Register tunnel error from server side"),
    ));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains(r#"<span class="indicator err">Error</span>"#),
        "{page}"
    );
    assert!(
        page.contains("Register tunnel error from server side"),
        "{page}"
    );
    assert!(text(&get(&panel, "/").await).contains("down, and being tried again"));
}

#[tokio::test]
async fn without_a_tunnel_the_dashboard_says_nothing_and_the_page_says_its_off() {
    let (panel, _engine) = panel();
    let dashboard = text(&get(&panel, "/").await);
    assert!(
        !dashboard.contains(r#"/admin/tunnel">Details"#),
        "no line for a feature not in use"
    );
    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("No tunnel is running"), "{page}");
    assert!(
        !page.contains(r#"action="/admin/tunnel"#),
        "nothing to set here: {page}"
    );
    assert!(!page.contains("WireGuard"), "{page}");
}

#[tokio::test]
async fn the_page_takes_no_config_any_more() {
    let (panel, _engine) = panel();
    for path in ["/tunnel", "/tunnel/remove"] {
        let response = post(&panel, path, "config=x").await;
        assert!(
            response.status().is_client_error(),
            "{path}: {}",
            response.status()
        );
    }
}
