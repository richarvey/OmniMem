//! `/tunnel`: OmniMem Cloud's tunnel, which an enrolled instance runs with
//! Cloudflare's `cloudflared` once it is switched on in the dashboard. The
//! app says how it is doing (`TunnelStatusCell`) and what is offered
//! (`CloudBackups::tunnel`); this page shows both, and changes nothing.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::response::Response;
use serde_json::{Value, json};

use crate::pages::starting;
use crate::render::page as render;
use crate::{PanelState, TunnelReport};

pub(crate) fn running(state: &PanelState) -> Option<TunnelReport> {
    state
        .tunnel_status()
        .lock()
        .ok()
        .and_then(|cell| cell.clone())
}

/// The dashboard's one line: nothing without a tunnel.
pub(crate) fn summary(state: &PanelState) -> Option<Value> {
    running(state).map(|r| json!(r))
}

pub(crate) async fn page(
    State(state): State<PanelState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if state.engine().is_none() {
        return starting(&state);
    }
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
            report => running(&state),
            enrolled,
            cloud,
        },
    )
}
