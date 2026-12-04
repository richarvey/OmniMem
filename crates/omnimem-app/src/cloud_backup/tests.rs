use super::*;

fn key_of(byte: u8) -> BackupKey {
    BackupKey([byte; 32])
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-cloud-backup-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_recovery_code_is_the_key_and_survives_being_typed_badly() {
    let key = BackupKey::generate().unwrap();
    let code = key.code();
    assert_eq!(code.len(), 56 + 13, "{code}");
    assert_eq!(code.split('-').count(), 14);
    assert!(code.split('-').all(|group| group.len() == 4));
    assert!(BackupKey::from_code(&code).unwrap() == key);

    // Lower case, no hyphens, spaces, and the letters people write for digits.
    let typed = code
        .to_ascii_lowercase()
        .replace('-', " ")
        .replace('0', "o")
        .replace('1', "l");
    assert!(BackupKey::from_code(&typed).unwrap() == key);

    // One character wrong is caught, not taken for another key.
    let mut wrong: Vec<char> = code.chars().collect();
    wrong[0] = if wrong[0] == 'A' { 'B' } else { 'A' };
    let wrong: String = wrong.into_iter().collect();
    let problem = BackupKey::from_code(&wrong).unwrap_err().to_string();
    assert!(problem.contains("mistake"), "{problem}");
    assert!(BackupKey::from_code("ABCD-EFGH").is_err());
    assert!(BackupKey::from_code(&code.replace('-', "!")).is_err());
    // Its id says which key it is and is not the key.
    assert_eq!(key.id().len(), 16);
    assert!(!code.to_ascii_lowercase().contains(&key.id()));
    assert_eq!(format!("{key:?}"), format!("BackupKey({})", key.id()));
}

#[test]
fn a_sealed_backup_opens_with_its_key_and_no_other() {
    let key = key_of(7);
    for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 17] {
        // Random, so it doesn't compress into a single chunk.
        let mut backup = vec![0u8; size];
        SystemRandom::new().fill(&mut backup).unwrap();
        let sealed = seal(&key, &backup).unwrap();
        assert!(sealed.starts_with(MAGIC));
        assert!(open(&key, &sealed).unwrap() == backup, "{size}");
        let problem = open(&key_of(8), &sealed).unwrap_err().to_string();
        assert!(problem.contains("doesn't open"), "{problem}");
    }
    // The same backup never seals to the same bytes, and nothing of it shows.
    let backup = br#"{"data":{"mem:episodic:1":"the launch codes"}}"#.repeat(50);
    let (one, two) = (seal(&key, &backup).unwrap(), seal(&key, &backup).unwrap());
    assert_ne!(one, two);
    assert!(!one.windows(6).any(|w| w == b"launch"));
    assert!(one.len() < backup.len(), "it is compressed first");
}

#[test]
fn a_backup_that_was_changed_cut_short_or_spliced_does_not_open() {
    let key = key_of(3);
    let mut backup = vec![0u8; 3 * CHUNK + 100];
    SystemRandom::new().fill(&mut backup).unwrap();
    let sealed = seal(&key, &backup).unwrap();
    let step = CHUNK + TAG;
    assert!(sealed.len() > HEADER + 3 * step);

    let mut flipped = sealed.clone();
    *flipped.last_mut().unwrap() ^= 1;
    assert!(open(&key, &flipped).is_err());
    let mut header = sealed.clone();
    header[MAGIC.len()] ^= 1;
    assert!(open(&key, &header).is_err());

    // Cut at a chunk's edge: every chunk left is whole, and it still fails.
    assert!(open(&key, &sealed[..HEADER + 2 * step]).is_err());
    assert!(open(&key, &sealed[..sealed.len() - 5]).is_err());
    // Two chunks swapped, and one dropped from the middle.
    let mut swapped = sealed.clone();
    let (a, b) = (HEADER, HEADER + step);
    let first = swapped[a..a + step].to_vec();
    swapped.copy_within(b..b + step, a);
    swapped[b..b + step].copy_from_slice(&first);
    assert!(open(&key, &swapped).is_err());
    let mut dropped = sealed[..HEADER + step].to_vec();
    dropped.extend_from_slice(&sealed[HEADER + 2 * step..]);
    assert!(open(&key, &dropped).is_err());
    // A chunk from another backup made with the same key.
    let other = seal(&key, &backup).unwrap();
    let mut spliced = sealed.clone();
    spliced[a..a + step].copy_from_slice(&other[a..a + step]);
    assert!(open(&key, &spliced).is_err());

    assert!(open(&key, b"not a backup at all, just some bytes").is_err());
    assert!(open(&key, &sealed).unwrap() == backup);
}

#[test]
fn a_backup_carries_its_settings_but_never_the_machines_own() {
    let key = key_of(5);
    let settings: BTreeMap<String, String> = [
        ("MCP_AUTH_TOKEN", "a-token"),
        ("ANTHROPIC_API_KEY", "a-key"),
        ("RSS_ENABLED", "true"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let store = br#"{"data":{"mem:episodic:1":{"content":"x"}},"feeds":[]}"#;
    let sealed = seal(&key, &pack(&settings, store).unwrap()).unwrap();
    let opened = contents(&key, &sealed).unwrap();
    assert_eq!(opened.settings, settings);
    assert_eq!(opened.backup, store);
    // Sealed, so neither a secret nor a setting's name shows.
    for hidden in [&b"a-token"[..], b"MCP_AUTH_TOKEN", b"episodic"] {
        assert!(!sealed.windows(hidden.len()).any(|w| w == hidden));
    }

    // A file that names the machine's own settings, or something that
    // isn't a setting at all, doesn't get them through.
    let mut sly = settings.clone();
    for name in [
        "OMNIMEM_DB",
        "MCP_HOST",
        "MCP_PORT",
        "MCP_TLS_KEY",
        "lower",
        "PATH=x",
        "",
    ] {
        sly.insert(name.to_owned(), "/somewhere/else".to_owned());
    }
    let opened = contents(&key, &seal(&key, &pack(&sly, store).unwrap()).unwrap()).unwrap();
    assert_eq!(opened.settings, settings);
    assert!(travels("MCP_AUTH_TOKEN") && travels("OAUTH_ADMIN_PASSWORD"));
    assert!(!travels("OMNIMEM_DB") && !travels("WIREGUARD_CONFIG_FILE"));

    // Sealed bytes that aren't this shape inside are refused, not guessed at.
    assert!(contents(&key, &seal(&key, store).unwrap()).is_err());
    let short = seal(&key, b"OMNIMEM-BACKUP-1\n\x00\x00\x10\x00{}").unwrap();
    assert!(contents(&key, &short).is_err());
}

#[test]
fn an_instance_keeps_the_key_it_has() {
    let dir = scratch("key");
    assert!(key(&dir).unwrap().is_none());
    let made = setup(&dir, None).unwrap();
    assert!(
        setup(&dir, None).unwrap() == made,
        "asked again, the same key"
    );
    assert!(key(&dir).unwrap() == Some(made.clone()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(key_path(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // Its own code is taken; another's is refused, not swapped in.
    assert!(setup(&dir, Some(&made.code())).unwrap() == made);
    let other = BackupKey::generate().unwrap();
    let problem = setup(&dir, Some(&other.code())).unwrap_err().to_string();
    assert!(problem.contains("already has a backup key"), "{problem}");
    assert!(key(&dir).unwrap() == Some(made));

    // A new instance takes the code of the one it replaces.
    assert!(forget_key(&dir).unwrap());
    assert!(!forget_key(&dir).unwrap());
    assert!(setup(&dir, Some(&other.code())).unwrap() == other);
    std::fs::write(key_path(&dir), "not a key").unwrap();
    assert!(key(&dir).is_err(), "never silently replaced");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_a_backups_id_goes_into_a_path() {
    assert!(backup_id("bkp_0a1b2c3d4e5f6g7h8j9k0m1n").is_ok());
    for bad in [
        "",
        "bkp_",
        "bkp_../../x",
        "inst_abc",
        "bkp_ABC",
        "bkp_a/b",
        "bkp_a?x=1",
    ] {
        assert!(backup_id(bad).is_err(), "{bad}");
    }
    assert_eq!(ask_again(None), Duration::from_secs(60));
    assert_eq!(ask_again(Some(1)), Duration::from_secs(15));
    assert_eq!(ask_again(Some(u64::MAX)), Duration::from_secs(3600));
}

#[test]
fn a_request_is_taken_once_and_answered_by_its_id() {
    let dir = scratch("request");
    assert!(take_request(&dir).is_none());
    let request = Request {
        id: "abc".into(),
        action: "backup".into(),
        backup_id: None,
        file: None,
        staged: false,
    };
    keep_private(&request_path(&dir), &serde_json::to_vec(&request).unwrap()).unwrap();
    assert_eq!(take_request(&dir), Some(request));
    assert!(take_request(&dir).is_none());
    answer_request(&dir, "abc", Err(anyhow!("no key")));
    let outcome: Outcome =
        serde_json::from_str(&std::fs::read_to_string(result_path(&dir)).unwrap()).unwrap();
    assert_eq!(
        outcome,
        Outcome {
            id: "abc".into(),
            ok: false,
            message: "no key".into()
        }
    );
    let _ = std::fs::remove_dir_all(&dir);
}

struct NoModel;

impl omnimem_core::TextEmbedder for NoModel {
    fn dimension(&self) -> usize {
        omnimem_core::VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, omnimem_core::EmbeddingError> {
        Ok(texts
            .iter()
            .map(|_| vec![0.0; omnimem_core::VECTOR_DIM])
            .collect())
    }
}

fn engine(backups: &Path) -> Engine {
    Engine::new(
        Arc::new(omnimem_store::Store::open_in_memory().unwrap()),
        Arc::new(NoModel),
        omnimem_engine::EngineConfig::from_env(backups.to_path_buf()),
    )
}

#[test]
fn the_machines_own_paths_and_names_stay_on_the_machine() {
    for name in [
        "HF_HOME",
        "HF_HUB_CACHE",
        "FEEDS_CONFIG_PATH",
        "MCP_ACME_DOMAIN",
        "MCP_ACME_ROOT",
        "ADMIN_TRUSTED_PROXIES",
        "WIREGUARD_PORT",
        "DAYDREAM_CORRECTION_LEXICON",
        "SKILL_EXPORT_DIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "VIBE_HOME",
        "HERMES_HOME",
        "OPENCODE_DB",
        "VSCODE_APPDATA",
        "VSCODE_PORTABLE",
        "OD_DATA_DIR",
        "VIBE_SESSION_LOGGING__SAVE_DIR",
    ] {
        assert!(!travels(name), "{name}");
    }
    // A model named on Hugging Face goes; one in a folder here doesn't.
    assert!(value_travels(
        "EMBEDDING_MODEL",
        "sentence-transformers/all-MiniLM-L6-v2"
    ));
    for here in [
        "/opt/models/minilm",
        "./models/minilm",
        "~/models",
        "C:\\models",
    ] {
        assert!(!value_travels("EMBEDDING_MODEL", here), "{here}");
    }
    assert!(!value_travels("ANTHROPIC_MODEL", "  "));
}

#[test]
fn a_backup_takes_the_settings_as_they_are_when_it_is_made() {
    let _env = crate::TestEnv::set(&[
        ("MCP_AUTH_TOKEN", Some("from-the-environment".as_ref())),
        ("NOT_AN_OMNIMEM_SETTING", Some("left-out".as_ref())),
        ("HF_HOME", Some("/var/lib/omnimem/huggingface".as_ref())),
    ]);
    let now: SettingsNow = Arc::new(|| {
        Some(
            [
                ("MCP_AUTH_TOKEN", "from-the-file"),
                ("ANTHROPIC_API_KEY", "saved-since-the-start"),
                ("HF_HOME", "/var/lib/omnimem/huggingface"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        )
    });
    let kept = settings_to_keep(Some(&now));
    // What was saved since the start is in, the environment wins where
    // it sets OmniMem's own settings, and nothing else of it comes along.
    assert_eq!(
        kept.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("saved-since-the-start")
    );
    assert_eq!(
        kept.get("MCP_AUTH_TOKEN").map(String::as_str),
        Some("from-the-environment")
    );
    assert!(!kept.contains_key("NOT_AN_OMNIMEM_SETTING"));
    assert!(!kept.contains_key("HF_HOME"));
}

#[test]
fn a_staged_copy_goes_once_read_and_nothing_else_a_request_names_does() {
    let dir = scratch("staged");
    let engine = engine(&dir.join("backups"));
    let staged = staged_path(&dir, "0a1b2c3d");
    keep_private(&staged, b"sealed bytes").unwrap();
    assert!(is_staged(&dir, &staged));
    let theirs = dir.join("mine.ombak");
    std::fs::write(&theirs, b"sealed bytes").unwrap();
    // Neither a file elsewhere nor one named like a staged copy outside
    // the folder counts.
    assert!(!is_staged(&dir, &theirs));
    assert!(!is_staged(&dir, &dir.join("restore-0a1b.ombak")));
    assert!(!is_staged(
        &dir,
        &dir.join("cloud").join("restore-../x.ombak")
    ));

    let ask = |file: &Path, staged: bool| Request {
        id: "abc".into(),
        action: "restore".into(),
        backup_id: None,
        file: Some(file.to_path_buf()),
        staged,
    };
    // No key here, so both fail; the staged copy goes all the same.
    assert!(serve_request(&engine, &dir, None, &ask(&staged, true), None).is_err());
    assert!(!staged.exists());
    // A file the request says is staged but isn't one is left alone.
    assert!(serve_request(&engine, &dir, None, &ask(&theirs, true), None).is_err());
    assert!(theirs.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restores_happen_one_at_a_time_and_never_share_a_file() {
    let dir = scratch("together");
    let engine = Arc::new(engine(&dir.join("backups")));
    let store = br#"{"data":{},"feeds":[]}"#;
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let engine = engine.clone();
            std::thread::spawn(move || restore_plain(&engine, store))
        })
        .collect();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    // Four restores in the same second: four backups of what was here,
    // and no restore file left behind.
    let names: Vec<String> = std::fs::read_dir(dir.join("backups"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names
            .iter()
            .filter(|n| n.starts_with("before_cloud_restore_"))
            .count(),
        4,
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("cloud_restore_")),
        "{names:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A control plane that lists one backup as `listed` says and answers
/// every part with `part`, noting the path of each request it is sent.
fn plane(
    listed: serde_json::Value,
    part: Vec<u8>,
) -> (Enrolment, Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let noted = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(request)) = lines.next() else {
                continue;
            };
            for line in lines.by_ref() {
                if line.map_or(true, |l| l.is_empty()) {
                    break;
                }
            }
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            noted.lock().unwrap().push(path.clone());
            let body = if path.contains("/parts/") {
                part.clone()
            } else {
                serde_json::to_vec(&serde_json::json!({ "backups": [listed.clone()] })).unwrap()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    let signer = aws_lc_rs::signature::Ed25519KeyPair::generate().unwrap();
    let enrolment: Enrolment = serde_json::from_value(serde_json::json!({
        "url": url,
        "instance_id": "inst_test",
        "enrolled_at": 1,
        "key": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signer.to_pkcs8().unwrap().as_ref()),
    }))
    .unwrap();
    (enrolment, seen)
}

fn listed(size: u64, parts: u32, key_id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "bkp_0a1b2c3d4e5f6g7h8j9k0m1n",
        "instance_id": "inst_test",
        "created_at": 1,
        "expires_at": 2,
        "size": size,
        "parts": parts,
        "key_id": key_id,
    })
}

const ID: &str = "bkp_0a1b2c3d4e5f6g7h8j9k0m1n";

#[test]
fn a_backup_sealed_with_another_key_is_refused_before_a_byte_of_it_is_fetched() {
    let key = key_of(9);
    let (enrolment, seen) = plane(listed(10, 1, "someone-elses"), vec![0; 10]);
    let problem = fetch_for_key(&enrolment, ID, &key).unwrap_err().to_string();
    assert!(problem.contains("another recovery code"), "{problem}");
    assert!(!seen.lock().unwrap().iter().any(|p| p.contains("/parts/")));
    // The key that sealed it fetches it.
    let (enrolment, _) = plane(listed(10, 1, &key.id()), vec![1; 10]);
    assert_eq!(fetch_for_key(&enrolment, ID, &key).unwrap().1, vec![1; 10]);
}

#[test]
fn a_listing_or_a_part_that_cant_be_right_is_refused() {
    let refused = |size: u64, parts: u32, part: Vec<u8>, why: &str| {
        let (enrolment, seen) = plane(listed(size, parts, "k"), part);
        let problem = fetch(&enrolment, ID).unwrap_err().to_string();
        assert!(problem.contains(why), "{why:?} not in {problem:?}");
        seen.lock()
            .unwrap()
            .iter()
            .filter(|p| p.contains("/parts/"))
            .count()
    };
    // Said before anything is fetched or kept.
    assert_eq!(refused(10, 0, vec![], "parts"), 0);
    assert_eq!(refused(10, 5000, vec![], "parts"), 0);
    assert_eq!(refused(u64::MAX, 1, vec![], "more than a backup can be"), 0);
    // A part longer than the whole, or a whole that comes up short.
    refused(10, 1, vec![0; 64], "longer than the backup");
    refused(10, 1, vec![0; 4], "6 bytes short");
}

#[test]
fn backups_and_dashboard_restores_are_on_unless_switched_off() {
    let _env = crate::TestEnv::set(&[(CLOUD_BACKUP, None), (CLOUD_RESTORE, None)]);
    assert!(enabled() && restore_enabled());
    drop(_env);
    let _env = crate::TestEnv::set(&[
        (CLOUD_BACKUP, Some("false".as_ref())),
        (CLOUD_RESTORE, Some("off".as_ref())),
    ]);
    assert!(!enabled() && !restore_enabled());
}
