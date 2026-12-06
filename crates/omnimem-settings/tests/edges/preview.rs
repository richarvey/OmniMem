//! A way to look at the pages a test store can't otherwise show: the Cloud
//! section as an enrolled instance sees it, against a stand-in for the app
//! with two months of made-up backups and a tunnel that is up. Nothing here
//! is a test of anything, so it is ignored unless asked for:
//!
//! ```text
//! PREVIEW_PORT=8793 cargo test -p omnimem-settings --test edges preview -- --ignored --nocapture
//! ```
//!
//! and then <http://127.0.0.1:8793/admin/cloud/backups>, with no sign-in.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, Uri};
use omnimem_settings::{
    CloudBackupRow, CloudBackups, CloudBackupsStatus, CloudRestored, CloudTunnel,
};
use omnimem_wireguard::{PeerStatus, Report, Status};

use crate::support::panel;

struct Enrolled {
    now: u64,
}

impl CloudBackups for Enrolled {
    fn status(&self) -> Result<CloudBackupsStatus, String> {
        Ok(CloudBackupsStatus {
            enrolled: true,
            key_ready: true,
        })
    }
    fn make_key(&self, _code: Option<&str>) -> Result<String, String> {
        self.recovery_code()
    }
    fn recovery_code(&self) -> Result<String, String> {
        Ok("0000-1111-2222-3333-4444-5555-6666-7777-8888-9999-AAAA-BBBB-CCCC-DDDD".into())
    }
    fn list(&self) -> Result<Vec<CloudBackupRow>, String> {
        // A backup a day for 46 days, growing, with two days missed and the
        // three oldest from a machine this key doesn't open.
        Ok((0..46u64)
            .filter(|day| ![17, 18].contains(day))
            .map(|day| CloudBackupRow {
                id: format!("bkp_{day:024}"),
                created_at: self.now - day * 86_400 - 3 * 3600,
                expires_at: self.now + (60 - day) * 86_400,
                bytes: 9_400_000 - day * 61_000 + (day % 5) * 23_000,
                records: Some(8_500 - day * 37),
                from: (day > 42).then(|| "the old box".to_owned()),
                opens: day <= 42,
            })
            .collect())
    }
    fn back_up(&self) -> Result<String, String> {
        Ok("Backed up 8500 records to OmniMem Cloud, 9.0 MB sealed.".into())
    }
    fn restore(&self, _id: &str) -> Result<CloudRestored, String> {
        Err("This is a preview: nothing is restored.".into())
    }
    fn download(&self, _id: &str) -> Result<Vec<u8>, String> {
        Err("This is a preview: there is nothing to download.".into())
    }
    fn delete(&self, _id: &str) -> Result<(), String> {
        Err("This is a preview: nothing is deleted.".into())
    }
    fn tunnel(&self) -> Option<CloudTunnel> {
        Some(CloudTunnel {
            asks: true,
            public_url: Some("https://harbour.tunnel.omnimem.cloud".into()),
            withdrawn: false,
        })
    }
}

#[tokio::test]
#[ignore = "serves the Cloud pages to look at: set PREVIEW_PORT"]
async fn preview() {
    let Some(port) = std::env::var("PREVIEW_PORT")
        .ok()
        .and_then(|port| port.parse::<u16>().ok())
    else {
        return;
    };
    let (panel, _engine) = panel();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    panel.set_cloud_backups(Arc::new(Enrolled { now }));
    panel.set_tunnel_status(Arc::new(Mutex::new(Some(Report {
        interface: "omnimem".into(),
        listening: Some("10.66.66.2:8765".into()),
        status: Some(Status {
            interface: "omnimem".into(),
            peers: vec![PeerStatus {
                public_key: "made-up".into(),
                endpoint: "203.0.113.7:51820".into(),
                allowed_ips: "10.66.66.0/24".into(),
                handshake_age: Some(48),
                rx: 18_734_112,
                tx: 4_301_877,
            }],
        }),
        error: None,
    }))));
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let panel = panel.clone();
        async move {
            let (mut parts, body) = request.into_parts();
            // The panel's own routes are written without the prefix its links carry.
            let path = parts
                .uri
                .path_and_query()
                .map_or("/", |pq| pq.as_str())
                .strip_prefix("/admin")
                .unwrap_or("/")
                .to_owned();
            let path = if path.is_empty() || path.starts_with('?') {
                format!("/{path}")
            } else {
                path
            };
            parts.uri = path
                .parse::<Uri>()
                .unwrap_or_else(|_| Uri::from_static("/"));
            let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024)
                .await
                .map(|b| b.to_vec())
                .unwrap_or_default();
            let mut response = panel.handle(Request::from_parts(parts, bytes)).await;
            // Outside the sign-in layer nothing turns the panel's own
            // redirect header into a Location, so do it here.
            if let Some(to) = response.headers().get("x-omnimem-redirect").cloned() {
                let to = format!("/admin{}", to.to_str().unwrap_or("/"));
                if let Ok(to) = to.parse() {
                    response.headers_mut().insert("location", to);
                }
            }
            response.map(Body::from)
        }
    });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}
