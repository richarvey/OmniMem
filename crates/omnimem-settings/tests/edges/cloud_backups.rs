//! The OmniMem Cloud half of `/backups`, against a stand-in for the app:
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

#[tokio::test]
async fn the_page_has_no_cloud_section_until_the_app_offers_one() {
    let (panel, _engine) = panel();
    let page = text(&get(&panel, "/backups").await);
    assert!(!page.contains("OmniMem Cloud"), "{page}");
}

#[tokio::test]
async fn it_says_how_to_enrol_then_offers_a_key_then_lists_what_is_held() {
    let (panel, _) = with(Cloud::default());
    let page = text(&get(&panel, "/backups").await);
    assert!(page.contains("isn't enrolled with OmniMem Cloud"));
    assert!(!page.contains("Make the backup key"));

    let (panel, cloud) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    let page = text(&get(&panel, "/backups").await);
    assert!(page.contains("Make the backup key") && page.contains("Use this code"));
    assert!(!page.contains("Back up now"), "nothing to seal with yet");

    *cloud.key.lock().unwrap() = true;
    let page = text(&get(&panel, "/backups").await);
    assert!(page.contains("Back up now") && page.contains("Show the recovery code"));
    assert!(
        page.contains("8500") && page.contains("9742.0 KB"),
        "{page}"
    );
    assert!(page.contains("from the old box"));
    // One it can't open is listed, to download or delete, not to restore.
    assert!(page.contains("/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore"));
    assert!(!page.contains("/backups/cloud/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/restore"));
    assert!(page.contains("Sealed with another recovery code"));
    assert!(page.contains("/backups/cloud/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/download"));
    assert!(!page.contains(CODE), "never shown unasked");
}

#[tokio::test]
async fn a_recovery_code_is_only_in_the_page_that_answers_the_click() {
    let (panel, _) = with(Cloud {
        enrolled: true,
        ..Cloud::default()
    });
    let made = post(&panel, "/backups/cloud/key", "").await;
    assert_eq!(made.status(), 200, "the page itself, not a redirect");
    assert_eq!(made.headers()["cache-control"], "no-store");
    assert!(!made.headers().contains_key("location"));
    let page = text(&made);
    assert!(page.contains(CODE) && page.contains("Write it down now"));
    assert!(page.contains("There is no reset"));

    let shown = post(&panel, "/backups/cloud/code", "").await;
    assert_eq!(shown.status(), 200);
    assert_eq!(shown.headers()["cache-control"], "no-store");
    assert!(text(&shown).contains(CODE));
    // And gone again on the next look.
    assert!(!text(&get(&panel, "/backups").await).contains(CODE));

    // A code typed in wrong is refused in words, without the code in them.
    let wrong = post(&panel, "/backups/cloud/key", "code=ABCD-EFGH").await;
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
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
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
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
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
        "/backups/cloud/bkp_bbbbbbbbbbbbbbbbbbbbbbbb/restore",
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
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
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
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/restore",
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
    let now = post(&panel, "/backups/cloud/now", "").await;
    assert!(location(&now).contains("message=Backed%20up%208500"));

    let file = get(
        &panel,
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/download",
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
        "/backups/cloud/bkp_aaaaaaaaaaaaaaaaaaaaaaaa/delete",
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
    let page = text(&get(&panel, "/backups").await);
    assert!(page.contains("could not reach https://api.omnimem.cloud"));
    assert!(
        page.contains("Create backup"),
        "the rest of the page still works"
    );
}
