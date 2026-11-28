//! `/configuration`: a settings file that can't be read or written, secrets
//! with nowhere to go, and the two ways in that aren't the page: the tray's
//! `set_file_setting` and a server's `SettingsFileSecrets`.

use std::sync::Arc;

use omnimem_settings::{Panel, SecretStore, SettingsFileSecrets, set_file_setting};

use crate::support::{get, post, said, scratch, text};

async fn save(panel: &Panel, form: &str) -> axum::http::Response<Vec<u8>> {
    post(panel, "/configuration", form).await
}

#[tokio::test]
async fn saving_without_a_settings_file_changes_nothing_and_says_why() {
    let panel = Panel::new();
    let answer = save(&panel, "MCP_PORT=9000").await;
    assert_eq!(answer.status(), 200);
    assert!(
        text(&answer).contains("no settings file to edit"),
        "{}",
        text(&answer)
    );
}

#[tokio::test]
async fn a_settings_file_that_cannot_be_read_is_reported_and_left_alone() {
    let dir = scratch("config-unreadable");
    // A folder where the file should be.
    let file = dir.0.join("omnimem.env");
    std::fs::create_dir_all(file.join("inside")).unwrap();
    let panel = Panel::new();
    panel.set_settings_path(file.clone());
    panel.set_secret_store(Arc::new(SettingsFileSecrets::new(file.clone())));

    let page = text(&get(&panel, "/configuration").await);
    assert!(page.contains("flash-error"), "{page}");
    assert!(page.contains("Could not read"), "{page}");
    // The secrets live in the same file, so they can't be saved either.
    assert!(page.contains("Secrets can't be saved to the settings file"));

    let refused = said(&save(&panel, "MCP_PORT=9000").await);
    assert!(refused.starts_with("Could not read "), "{refused}");
    assert!(file.join("inside").is_dir(), "nothing was replaced");
}

#[tokio::test]
async fn a_settings_file_that_cannot_be_written_is_reported() {
    let dir = scratch("config-unwritable");
    let file = dir.0.join("omnimem.env");
    std::fs::write(&file, "MCP_PORT=8000\n").unwrap();
    // The name the new file is written under is taken, by something that
    // can't be cleared away.
    std::fs::create_dir_all(dir.0.join("omnimem.env.partial").join("inside")).unwrap();
    let panel = Panel::new();
    panel.set_settings_path(file.clone());

    let refused = said(&save(&panel, "MCP_PORT=9000").await);
    assert!(refused.starts_with("Could not write "), "{refused}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "MCP_PORT=8000\n",
        "the file is as it was"
    );
    assert_eq!(
        set_file_setting(&file, "DAYDREAM", "hooks").unwrap_err(),
        refused
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_omnimem_may_not_write_to_says_to_use_an_administrator() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("config-read-only");
    let folder = dir.0.join("etc");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("omnimem.env");
    std::fs::write(&file, "MCP_PORT=8000\n").unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root writes where it likes, so there is nothing to see as root.
    let binds = std::fs::write(folder.join("probe"), "x").is_err();
    let panel = Panel::new();
    panel.set_settings_path(file.clone());

    let answer = said(&save(&panel, "MCP_PORT=9000").await);
    // A settings file in a folder that would have to be made there first.
    let deeper = folder.join("not-yet").join("omnimem.env");
    let made = set_file_setting(&deeper, "DAYDREAM", "hooks");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if binds {
        assert!(
            answer.contains("isn't allowed to change") && answer.contains("administrator"),
            "{answer}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "MCP_PORT=8000\n");
        let problem = made.unwrap_err();
        assert!(problem.starts_with("Could not create "), "{problem}");
        assert!(!deeper.parent().unwrap().exists());
    }
}

#[tokio::test]
async fn a_secret_of_more_than_one_line_stops_the_whole_save() {
    let dir = scratch("config-secret-lines");
    let file = dir.0.join("omnimem.env");
    let secrets = Arc::new(SettingsFileSecrets::new(file.clone()));
    let panel = Panel::new();
    panel.set_settings_path(file.clone());
    panel.set_secret_store(secrets.clone());

    let refused = said(&save(&panel, "MCP_PORT=9000&MCP_AUTH_TOKEN=first%0Asecond").await);
    assert!(refused.starts_with("Nothing was saved. "), "{refused}");
    assert!(refused.contains("MCP_AUTH_TOKEN"), "{refused}");
    assert!(refused.contains("a single line"), "{refused}");
    assert!(!file.exists(), "not even the port");
    assert_eq!(secrets.get("MCP_AUTH_TOKEN").unwrap(), None);
}

#[tokio::test]
async fn with_nowhere_to_keep_secrets_the_settings_save_and_the_secret_is_named() {
    let dir = scratch("config-no-secrets");
    let file = dir.0.join("omnimem.env");
    let panel = Panel::new();
    panel.set_settings_path(file.clone());

    let page = text(&get(&panel, "/configuration").await);
    assert!(
        page.contains("Secrets can't be saved to the system keychain"),
        "{page}"
    );

    let answer = said(
        &save(
            &panel,
            "MCP_PORT=9100&HF_TOKEN=hf_made_up&clear%3AANTHROPIC_API_KEY=on",
        )
        .await,
    );
    assert_eq!(
        answer,
        "The settings were saved, but not every secret: ANTHROPIC_API_KEY wasn't saved: \
         there's nowhere to keep secrets; HF_TOKEN wasn't saved: there's nowhere to keep secrets."
    );
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("MCP_PORT=9100\n"), "{written}");
    assert!(!written.contains("hf_made_up"), "{written}");
}

#[test]
fn the_tray_sets_one_setting_and_says_whether_the_file_changed() {
    let dir = scratch("config-one-setting");
    let file = dir.0.join("nested").join("omnimem.env");

    // The folder and the file are made on the first change.
    assert_eq!(set_file_setting(&file, "DAYDREAM", "hooks"), Ok(true));
    assert_eq!(set_file_setting(&file, "DAYDREAM", "hooks"), Ok(false));
    assert_eq!(set_file_setting(&file, "MCP_PORT", "9000"), Ok(true));
    assert_eq!(set_file_setting(&file, "DAYDREAM", "off"), Ok(true));
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(
        written.contains("DAYDREAM=off\n") && written.contains("MCP_PORT=9000\n"),
        "{written}"
    );
    assert!(!written.contains("hooks"), "{written}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a new settings file is its owner's alone");
    }
    assert!(
        !dir.0.join("nested").join("omnimem.env.partial").exists(),
        "nothing is left beside it"
    );

    // A folder in the file's place is an error, not an empty file.
    let folder = dir.0.join("nested");
    let problem = set_file_setting(&folder, "DAYDREAM", "hooks").unwrap_err();
    assert!(problem.starts_with("Could not read "), "{problem}");
}

#[test]
fn secrets_kept_in_the_settings_file_come_and_go_beside_the_rest() {
    let dir = scratch("config-file-secrets");
    let file = dir.0.join("omnimem.env");
    let secrets = SettingsFileSecrets::new(file.clone());
    assert_eq!(secrets.place(), "the settings file");

    // Nothing there yet: no secret, and removing one makes no file.
    assert_eq!(secrets.get("HF_TOKEN"), Ok(None));
    assert_eq!(secrets.delete("HF_TOKEN"), Ok(()));
    assert!(!file.exists());

    std::fs::write(&file, "MCP_PORT=9100\nHF_TOKEN=\n").unwrap();
    assert_eq!(
        secrets.get("HF_TOKEN"),
        Ok(None),
        "an empty value is no secret"
    );
    secrets.set("HF_TOKEN", "hf made up").unwrap();
    assert_eq!(secrets.get("HF_TOKEN"), Ok(Some("hf made up".to_owned())));
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("MCP_PORT=9100\n"), "{written}");
    assert!(
        written.contains("HF_TOKEN=\"hf made up\"\n"),
        "a value with a space is quoted: {written}"
    );

    secrets.delete("HF_TOKEN").unwrap();
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(!written.contains("HF_TOKEN"), "{written}");
    assert!(written.contains("MCP_PORT=9100\n"), "{written}");

    // A file that can't be read is an error for every call.
    let folder = SettingsFileSecrets::new(dir.0.clone());
    assert!(folder.get("HF_TOKEN").is_err());
    assert!(folder.set("HF_TOKEN", "x").is_err());
    assert!(folder.delete("HF_TOKEN").is_err());
}
