//! `/cloud/backups` and the menu's Cloud section, against a stand-in for the app:
//! what the page shows at each stage, that a recovery code is only ever in
//! the page that answers the click, and where a restore's settings go.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use omnimem_settings::{
    CloudBackupRow, CloudBackups, CloudBackupsStatus, CloudRestored, SecretStore,
    SettingsFileSecrets,
};

use crate::support::{get, panel, post, scratch, text};

// Made up: the shape of a recovery code, and no key behind it.
const CODE: &str = "0000-1111-2222-3333-4444-5555-6666-7777-8888-9999-AAAA-BBBB-CCCC-DDDD";

#[derive(Default)]
struct Cloud {
    enrolled: bool,
    key: Mutex<bool>,
    unreachable: bool,
    deleted: Mutex<Vec<String>>,
    tunnel: Option<omnimem_settings::CloudTunnel>,
    /// The instance's page on the dashboard, when the app can say.
    account: Option<String>,
}

impl CloudBackups for Cloud {
    fn status(&self) -> Result<CloudBackupsStatus, String> {
        Ok(CloudBackupsStatus {
            enrolled: self.enrolled,
            key_ready: *self.key.lock().unwrap(),
        })
    }
    fn make_key(&self, code: Option<&str>) -> Result<String, String> {
        if code.is_some_and(|c| c != CODE) {
            return Err("that recovery code has a mistake in it".into());
        }
        *self.key.lock().unwrap() = true;
        Ok(CODE.into())
    }
    fn recovery_code(&self) -> Result<String, String> {
        Ok(CODE.into())
    }
    fn list(&self) -> Result<Vec<CloudBackupRow>, String> {
        if self.unreachable {
            return Err("could not reach https://api.omnimem.cloud".into());
        }
        let row = |id: &str, from: Option<&str>, opens| CloudBackupRow {
            id: id.into(),
            created_at: 1_795_996_800,
            expires_at: 1_801_353_600,
            bytes: 9_975_808,
            records: Some(8500),
            from: from.map(str::to_owned),
            opens,
        };
        Ok(vec![
            row("bkp_aaaaaaaaaaaaaaaaaaaaaaaa", None, true),
            row("bkp_bbbbbbbbbbbbbbbbbbbbbbbb", Some("the old box"), false),
        ])
    }
    fn back_up(&self) -> Result<String, String> {
        Ok("Backed up 8500 records to OmniMem Cloud, 9.5 MB sealed.".into())
    }
    fn restore(&self, id: &str) -> Result<CloudRestored, String> {
        if id != "bkp_aaaaaaaaaaaaaaaaaaaaaaaa" {
            return Err("That backup was sealed with another recovery code.".into());
        }
        let settings: BTreeMap<String, String> = [
            ("MCP_AUTH_TOKEN", "the-old-token"),
            ("RECENCY_DECAY_DAYS", "45"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        Ok(CloudRestored {
            records: 8500,
            settings,
        })
    }
    fn download(&self, _id: &str) -> Result<Vec<u8>, String> {
        Ok(b"OMNIBAK1 and then nothing anyone can read".to_vec())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.deleted.lock().unwrap().push(id.to_owned());
        Ok(())
    }
    fn tunnel(&self) -> Option<omnimem_settings::CloudTunnel> {
        self.tunnel.clone()
    }
    fn account_url(&self) -> Option<String> {
        self.account.clone()
    }
}

fn with(cloud: Cloud) -> (omnimem_settings::Panel, Arc<Cloud>) {
    let (panel, _engine) = panel();
    let cloud = Arc::new(cloud);
    panel.set_cloud_backups(cloud.clone());
    (panel, cloud)
}

fn location(response: &axum::http::Response<Vec<u8>>) -> String {
    response.headers()["location"].to_str().unwrap().to_owned()
}

/// An enrolled instance's menu links to its own page on OmniMem Cloud's
/// dashboard, in a new tab, last in the Cloud section. One that isn't
/// enrolled has no such link, whatever the app would say, and nor does one
/// whose app can't say where the page is.
#[tokio::test]
async fn the_menu_links_to_this_instances_page_on_omnimem_cloud() {
    let account = "https://omnimem.cloud/app/instance?id=inst_01JABCDEF";
    let link = format!(r#"<a href="{account}" class="nav-link" target="_blank" rel="noopener">"#);
    let (panel, _) = with(Cloud {
        enrolled: true,
        account: Some(account.into()),
        ..Cloud::default()
    });
    for uri in ["/", "/memories", "/cloud/telepathy", "/tunnel"] {
        let page = text(&get(&panel, uri).await);
        let at = page.find(&link).unwrap_or_else(|| panic!("{uri}: {page}"));
        let rest = &page[at..];
        let label = &rest[..rest.find("</a>").unwrap()];
        assert!(label.contains("OmniMem Cloud"), "{uri}: {label}");
        assert!(label.contains("(opens in a new tab)"), "{uri}: {label}");
        assert!(!label.contains("aria-current"), "{uri}: {label}");
        // After the section's own pages, before System.
        let tunnel = page
            .find(r#"href="/admin/tunnel" class="nav-link"#)
            .unwrap();
        let system = page.find(r#"nav-section-label">System<"#).unwrap();
        assert!(tunnel < at && at < system, "{uri}");
    }

    let (silent, _) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    let page = text(&get(&silent, "/").await);
    assert!(page.contains(r#"nav-section-label">Cloud<"#), "{page}");
    assert!(!page.contains("/app/instance") && !page.contains("_blank\" rel=\"noopener\"><span"));

    let (unenrolled, _) = with(Cloud {
        account: Some(account.into()),
        ..Cloud::default()
    });
    for uri in ["/", "/cloud/backups", "/tunnel"] {
        let page = text(&get(&unenrolled, uri).await);
        assert!(!page.contains("/app/instance"), "{uri}: {page}");
    }
}

/// Nothing of OmniMem Cloud is in the menu, or on the Backups page, of an
/// instance that isn't enrolled. Enrolled, the section appears without a
/// restart, and goes again when the enrolment does.
#[tokio::test]
async fn the_menu_has_a_cloud_section_only_on_an_enrolled_instance() {
    let cloud_link = r#"href="/admin/cloud/backups""#;
    // The app gave the panel no way to OmniMem Cloud at all.
    let (bare, _engine) = panel();
    for uri in ["/", "/backups", "/tunnel"] {
        let page = text(&get(&bare, uri).await);
        assert!(!page.contains(cloud_link), "{uri}: {page}");
        assert!(!page.contains(r#"nav-section-label">Cloud<"#), "{uri}");
        assert!(!page.contains(r#"<span class="nav-label">Tunnel"#), "{uri}");
    }
    assert!(!text(&get(&bare, "/backups").await).contains("OmniMem Cloud"));
    // The page itself isn't there either.
    assert_eq!(get(&bare, "/cloud/backups").await.status(), 404);

    // Offered, and not enrolled: still nothing in the menu or on Backups.
    let (panel, _) = with(Cloud::default());
    for uri in ["/", "/backups", "/tunnel"] {
        let page = text(&get(&panel, uri).await);
        assert!(!page.contains(cloud_link), "{uri}: {page}");
        assert!(!page.contains(r#"<span class="nav-label">Tunnel"#), "{uri}");
    }
    // By its address, the page says how to enrol and offers nothing else.
    let page = text(&get(&panel, "/cloud/backups").await);
    assert!(page.contains("isn't enrolled with OmniMem Cloud"), "{page}");
    assert!(page.contains("omnimem cloud enrol"), "{page}");
    assert!(!page.contains("Make the backup key") && !page.contains("Back up now"));

    // Enrolled: the section, with both its pages, on every page's menu.
    let (panel, _) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    for uri in ["/", "/backups", "/tunnel", "/daydream"] {
        let page = text(&get(&panel, uri).await);
        assert!(
            page.contains(r#"nav-section-label">Cloud<"#),
            "{uri}: {page}"
        );
        assert!(page.contains(cloud_link), "{uri}");
        assert!(
            page.contains(r#"href="/admin/tunnel" class="nav-link"#),
            "{uri}"
        );
    }
    // Each is marked as the page you are on, and Backups points across.
    assert!(
        text(&get(&panel, "/cloud/backups").await)
            .contains(r#"aria-current="page"><span class="nav-label">Cloud backups"#)
    );
    assert!(
        text(&get(&panel, "/tunnel").await)
            .contains(r#"aria-current="page"><span class="nav-label">Tunnel"#)
    );
    assert!(
        text(&get(&panel, "/backups").await)
            .contains("are under <a href=\"/admin/cloud/backups\">Cloud backups</a>")
    );
    // A stylesheet needs no look at the enrolment.
    assert_eq!(get(&panel, "/static/style.css").await.status(), 200);
}

#[tokio::test]
async fn it_offers_a_key_then_lists_what_is_held_with_its_figures() {
    let (panel, cloud) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    let page = text(&get(&panel, "/cloud/backups").await);
    assert!(page.contains("Make the backup key") && page.contains("Use this code"));
    assert!(!page.contains("Back up now"), "nothing to seal with yet");
    // The steps say where it has got to.
    assert!(page.contains("Enrolled") && page.contains("Keep the recovery code"));

    *cloud.key.lock().unwrap() = true;
    let page = text(&get(&panel, "/cloud/backups").await);
    assert!(page.contains("Back up now") && page.contains("Show the recovery code"));
    assert!(page.contains("8,500") && page.contains("9.5 MB"), "{page}");
    assert!(page.contains("from the old box"));
    // The figures at the top: two held, 19 MB between them, and the newest
    // is from long before today, which is said.
    assert!(page.contains("<dt>Backups held</dt><dd>2</dd>"), "{page}");
    assert!(page.contains("19.0 MB"), "{page}");
    assert!(page.contains("The newest backup is"), "{page}");
    // The chart is a column a day up to today, so the days since the
    // newest backup show as days with none.
    assert!(page.contains("A backup a day"), "{page}");
    assert!(
        page.contains("class=\"fill-missed\"") && page.contains(": no backup</title>"),
        "{page}"
    );
    assert!(page.contains("with no backup: OmniMem wasn"), "{page}");
    // One it can't open is listed, to download or delete, not to restore.
    assert!(page.contains("/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore"));
    assert!(!page.contains("/cloud/backups/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/restore"));
    assert!(page.contains("sealed with another recovery code"));
    assert!(page.contains("/cloud/backups/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/download"));
    assert!(!page.contains(CODE), "never shown unasked");
}

#[tokio::test]
async fn a_recovery_code_is_only_in_the_page_that_answers_the_click() {
    let (panel, _) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    let made = post(&panel, "/cloud/backups/key", "").await;
    assert_eq!(made.status(), 200, "the page itself, not a redirect");
    assert_eq!(made.headers()["cache-control"], "no-store");
    assert!(!made.headers().contains_key("location"));
    let page = text(&made);
    assert!(page.contains(CODE) && page.contains("Write it down now"));
    assert!(page.contains("There is no reset"));

    let shown = post(&panel, "/cloud/backups/code", "").await;
    assert_eq!(shown.status(), 200);
    assert_eq!(shown.headers()["cache-control"], "no-store");
    assert!(text(&shown).contains(CODE));
    // And gone again on the next look.
    assert!(!text(&get(&panel, "/cloud/backups").await).contains(CODE));

    // A code typed in wrong is refused in words, without the code in them.
    let wrong = post(&panel, "/cloud/backups/key", "code=ABCD-EFGH").await;
    assert_eq!(wrong.status(), 303);
    let to = location(&wrong);
    assert!(to.contains("error=") && to.contains("mistake"), "{to}");
    assert!(!to.contains("ABCD"), "{to}");
}

#[tokio::test]
async fn a_restore_puts_settings_back_only_when_asked_and_secrets_where_secrets_go() {
    let (panel, _) = with(Cloud {
        enrolled: true,
        key: Mutex::new(true),
        ..Cloud::default()
    });
    let dir = scratch("cloud-backups");
    let settings = dir.0.join("omnimem.env");
    std::fs::write(&settings, "MCP_PORT=8765\nMCP_AUTH_TOKEN=the-new-token\n").unwrap();
    panel.set_settings_path(settings.clone());
    let secrets = dir.0.join("secrets.env");
    panel.set_secret_store(Arc::new(SettingsFileSecrets::new(secrets.clone())));

    let plain = post(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
        "",
    )
    .await;
    assert_eq!(plain.status(), 303);
    assert!(location(&plain).contains("Restored%208500%20records"));
    assert!(
        !std::fs::read_to_string(&settings)
            .unwrap()
            .contains("RECENCY_DECAY_DAYS")
    );
    assert!(!secrets.exists());

    let asked = post(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
        "settings=1",
    )
    .await;
    let to = location(&asked);
    assert!(to.contains("2%20of%20the%20backup"), "{to}");
    assert!(!to.contains("the-old-token"), "a value is never said: {to}");
    let file = std::fs::read_to_string(&settings).unwrap();
    assert!(file.contains("RECENCY_DECAY_DAYS=45") && file.contains("MCP_PORT=8765"));
    // The token is a secret, so it went where this panel keeps secrets.
    let store = SettingsFileSecrets::new(secrets);
    assert_eq!(
        store.get("MCP_AUTH_TOKEN").unwrap().as_deref(),
        Some("the-old-token")
    );

    let other = post(
        &panel,
        "/cloud/backups/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/restore",
        "settings=1",
    )
    .await;
    assert!(location(&other).contains("error="));
}

#[tokio::test]
async fn without_a_secret_store_a_restores_secrets_are_left_out_not_written_in_plain() {
    let (panel, _) = with(Cloud {
        enrolled: true,
        key: Mutex::new(true),
        ..Cloud::default()
    });
    let dir = scratch("cloud-backups-no-secrets");
    let settings = dir.0.join("omnimem.env");
    std::fs::write(&settings, "MCP_PORT=8765\n").unwrap();
    panel.set_settings_path(settings.clone());

    let asked = post(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
        "settings=1",
    )
    .await;
    let to = urlencoding_decode(&location(&asked));
    assert!(
        to.contains("Not put back") && to.contains("MCP_AUTH_TOKEN"),
        "{to}"
    );
    let file = std::fs::read_to_string(&settings).unwrap();
    assert!(file.contains("RECENCY_DECAY_DAYS=45"), "{file}");
    assert!(
        !file.contains("MCP_AUTH_TOKEN") && !file.contains("the-old-token"),
        "{file}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn settings_that_cant_be_put_back_are_said_beside_the_records_that_were() {
    use std::os::unix::fs::PermissionsExt;
    let (panel, _) = with(Cloud {
        enrolled: true,
        key: Mutex::new(true),
        ..Cloud::default()
    });
    let dir = scratch("cloud-backups-stuck");
    let folder = dir.0.join("settings");
    std::fs::create_dir_all(&folder).unwrap();
    let settings = folder.join("omnimem.env");
    std::fs::write(&settings, "MCP_PORT=8765\n").unwrap();
    panel.set_settings_path(settings.clone());
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();

    let asked = post(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
        "settings=1",
    )
    .await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Root writes regardless; anyone else is told both halves.
    if !std::fs::read_to_string(&settings)
        .unwrap()
        .contains("RECENCY_DECAY_DAYS")
    {
        let to = urlencoding_decode(&location(&asked));
        assert!(to.contains("error="), "{to}");
        assert!(to.contains("Restored 8500 records"), "{to}");
        assert!(to.contains("failed part of the way"), "{to}");
    }
}

fn urlencoding_decode(text: &str) -> String {
    let raw = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            out.push(
                u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).unwrap(), 16).unwrap(),
            );
            i += 3;
        } else {
            out.push(if raw[i] == b'+' { b' ' } else { raw[i] });
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn it_backs_up_downloads_and_deletes_and_says_when_the_cloud_cannot_be_reached() {
    let (panel, cloud) = with(Cloud {
        enrolled: true,
        key: Mutex::new(true),
        ..Cloud::default()
    });
    let now = post(&panel, "/cloud/backups/now", "").await;
    assert!(location(&now).contains("message=Backed%20up%208500"));

    let file = get(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/download",
    )
    .await;
    assert_eq!(file.status(), 200);
    assert_eq!(
        file.headers()["content-disposition"],
        "attachment; filename=\"omnimem-backup-bkp_aaaaaaaaaaaaaaaaaaaaaaaa.ombak\""
    );
    assert!(file.body().starts_with(b"OMNIBAK1"));

    let gone = post(
        &panel,
        "/cloud/backups/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/delete",
        "",
    )
    .await;
    assert!(location(&gone).contains("message=Deleted"));
    assert_eq!(
        *cloud.deleted.lock().unwrap(),
        ["bkp_aaaaaaaaaaaaaaaaaaaaaaaa"]
    );

    let (panel, _) = with(Cloud {
        enrolled: true,
        key: Mutex::new(true),
        unreachable: true,
        ..Cloud::default()
    });
    let page = text(&get(&panel, "/cloud/backups").await);
    assert!(page.contains("could not reach https://api.omnimem.cloud"));
    assert!(
        page.contains("OmniMem Cloud couldn&#x27;t be asked.")
            || page.contains("couldn't be asked."),
        "{page}"
    );
    // What can still be done is still offered, and the local page is untouched.
    assert!(page.contains("Back up now"), "{page}");
    assert!(
        text(&get(&panel, "/backups").await).contains("Create backup"),
        "the Backups page doesn't wait on OmniMem Cloud"
    );
}

/// The tunnel page says what OmniMem Cloud offers an enrolled instance,
/// and nothing of it to anyone else.
#[tokio::test]
async fn the_tunnel_page_says_what_omnimem_cloud_offers_an_enrolled_instance() {
    let offered = |asks, public_url: Option<&str>, withdrawn| Cloud {
        enrolled: true,
        tunnel: Some(omnimem_settings::CloudTunnel {
            asks,
            public_url: public_url.map(str::to_owned),
            withdrawn,
        }),
        ..Cloud::default()
    };
    // Not enrolled, the page says so and nothing of an offer.
    let (panel, _) = with(Cloud {
        tunnel: offered(true, Some("https://harbour.tunnel.omnimem.cloud"), false).tunnel,
        ..Cloud::default()
    });
    let page = text(&get(&panel, "/tunnel").await);
    assert!(!page.contains("harbour.tunnel"), "{page}");
    assert!(
        page.contains("isn&#x27;t enrolled") || page.contains("isn't enrolled"),
        "{page}"
    );

    // Enrolled and asking, with nothing offered yet.
    let (panel, _) = with(offered(true, None, false));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains("asks OmniMem Cloud about once a minute"),
        "{page}"
    );
    assert!(page.contains("No tunnel is running."), "{page}");

    // Offered: the name it will be reached by, before the tunnel is up.
    let (panel, _) = with(offered(
        true,
        Some("https://harbour.tunnel.omnimem.cloud"),
        false,
    ));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(
        page.contains("https://harbour.tunnel.omnimem.cloud"),
        "{page}"
    );
    assert!(page.contains("it isn't up yet"), "{page}");
    assert!(page.contains("in force"), "{page}");

    // Taken back by OmniMem Cloud, and switched off from this side.
    let (panel, _) = with(offered(
        true,
        Some("https://harbour.tunnel.omnimem.cloud"),
        true,
    ));
    assert!(text(&get(&panel, "/tunnel").await).contains("has taken its tunnel back"));
    let (panel, _) = with(offered(false, None, false));
    let page = text(&get(&panel, "/tunnel").await);
    assert!(page.contains("CLOUD_TUNNEL"), "{page}");
    assert!(page.contains(r#"href="/admin/configuration#setting-CLOUD_TUNNEL""#));
}
