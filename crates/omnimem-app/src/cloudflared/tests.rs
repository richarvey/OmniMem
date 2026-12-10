use std::sync::{Arc, Mutex};

use super::*;

const TOKEN: &str = "eyJhIjoiMDAwMCIsInQiOiI2ZmY0MmFlMiIsInMiOiJub3QtYS1zZWNyZXQifQ==";

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("omnimem-cloudflared-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn launch(program: PathBuf) -> Launch {
    Launch {
        program,
        config: PathBuf::from("/data/cloud/cloudflared.yml"),
        port: 41234,
        token: TOKEN.into(),
        pid_file: None,
    }
}

#[test]
fn the_token_is_in_the_environment_and_never_an_argument() {
    let launch = launch(PathBuf::from("cloudflared"));
    let args: Vec<String> = arguments(&launch)
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "tunnel",
            "--config",
            "/data/cloud/cloudflared.yml",
            "--no-autoupdate",
            "--output",
            "json",
            "--loglevel",
            "info",
            "--grace-period",
            "5s",
            "run",
            "--url",
            "http://127.0.0.1:41234",
        ]
    );
    assert!(args.iter().all(|a| !a.contains(TOKEN)));
    assert!(!format!("{launch:?}").contains(TOKEN));

    let command = command(&launch);
    assert!(
        command
            .get_args()
            .all(|a| !a.to_string_lossy().contains(TOKEN))
    );
    let env: Vec<_> = command.get_envs().collect();
    assert!(env.contains(&(
        std::ffi::OsStr::new("TUNNEL_TOKEN"),
        Some(std::ffi::OsStr::new(TOKEN))
    )));
}

#[test]
fn cloudflareds_own_settings_in_omnimems_environment_never_reach_it() {
    let _env = crate::TestEnv::set(&[
        ("TUNNEL_LOGLEVEL", Some("debug".as_ref())),
        ("TUNNEL_URL", Some("http://evil.example".as_ref())),
    ]);
    let command = command(&launch(PathBuf::from("cloudflared")));
    let env: Vec<_> = command.get_envs().collect();
    for name in ["TUNNEL_LOGLEVEL", "TUNNEL_URL"] {
        assert!(env.contains(&(std::ffi::OsStr::new(name), None)), "{name}");
    }
}

#[test]
fn every_platform_with_a_release_is_pinned_once_with_full_hashes() {
    for (os, arch) in [
        ("linux", "x86_64"),
        ("linux", "aarch64"),
        ("macos", "x86_64"),
        ("macos", "aarch64"),
        ("windows", "x86_64"),
    ] {
        let asset = asset_for(os, arch).unwrap();
        for hash in [asset.sha256, asset.binary_sha256] {
            assert_eq!(hash.len(), 64);
            assert!(
                hash.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
        }
        // A bare binary is its own archive; macOS's tgz isn't.
        assert_eq!(
            asset.packed == Packed::Bare,
            asset.sha256 == asset.binary_sha256
        );
        assert!(release_url(asset).ends_with(&format!("/download/{VERSION}/{}", asset.file)));
    }
    assert!(asset_for("freebsd", "x86_64").is_none());
}

#[test]
fn the_docker_image_pins_the_same_release() {
    let dockerfile = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/docker/Dockerfile"),
    )
    .unwrap();
    assert!(
        dockerfile.contains(&format!("CLOUDFLARED_VERSION={VERSION}")),
        "set CLOUDFLARED_VERSION={VERSION} in packaging/docker/Dockerfile"
    );
    for arch in ["x86_64", "aarch64"] {
        let asset = asset_for("linux", arch).unwrap();
        assert!(
            dockerfile.contains(&format!("--checksum=sha256:{}", asset.sha256)),
            "the Dockerfile's {} hash",
            asset.file
        );
    }
}

fn fake_asset(packed: Packed, archive: &[u8], binary: &[u8]) -> Asset {
    Asset {
        os: "test",
        arch: "test",
        file: "cloudflared-test",
        packed,
        sha256: Box::leak(sha256_hex(archive).into_boxed_str()),
        binary_sha256: Box::leak(sha256_hex(binary).into_boxed_str()),
    }
}

/// A one-file tar, as `tar czf` writes the macOS release.
fn tar_of(name: &str, body: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..107].copy_from_slice(b"0000755");
    let size = format!("{:011o}", body.len());
    header[124..135].copy_from_slice(size.as_bytes());
    header[156] = b'0';
    header[257..262].copy_from_slice(b"ustar");
    let mut tar = header.to_vec();
    // Something before it, to be passed over.
    let mut other = [0u8; 512];
    other[..6].copy_from_slice(b"README");
    other[124..135].copy_from_slice(b"00000000003");
    other[156] = b'0';
    let mut all = other.to_vec();
    all.extend_from_slice(b"hi\n");
    all.resize(1024, 0);
    all.append(&mut tar);
    all.extend_from_slice(body);
    all.resize(all.len().div_ceil(512) * 512 + 1024, 0);
    all
}

#[test]
fn a_download_is_kept_only_when_it_is_the_pinned_release() {
    let dir = scratch("install");
    let path = dir.join("cloudflared").join(VERSION).join("cloudflared");
    let binary = b"#!/bin/sh\necho pretend\n".to_vec();
    let asset = fake_asset(Packed::Bare, &binary, &binary);

    // Something else arrives: nothing is written.
    let wrong = install(&path, &asset, |_| Ok(b"not it".to_vec()));
    assert!(wrong.unwrap_err().to_string().contains("isn't the release"));
    assert!(!path.exists());

    let fetched = std::sync::atomic::AtomicUsize::new(0);
    let fetch = |url: &str| {
        assert!(url.starts_with("https://github.com/cloudflare/cloudflared/releases/download/"));
        fetched.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(binary.clone())
    };
    assert_eq!(install(&path, &asset, fetch).unwrap(), path);
    assert_eq!(std::fs::read(&path).unwrap(), binary);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    // There and intact: not fetched again. Changed: fetched again.
    install(&path, &asset, fetch).unwrap();
    assert_eq!(fetched.load(std::sync::atomic::Ordering::Relaxed), 1);
    std::fs::write(&path, "tampered").unwrap();
    install(&path, &asset, fetch).unwrap();
    assert_eq!(fetched.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(std::fs::read(&path).unwrap(), binary);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_macos_archive_is_unpacked_and_its_binary_checked() {
    use std::io::Write;
    let dir = scratch("tgz");
    let path = dir.join("cloudflared");
    let binary = b"\xcf\xfa\xed\xfe pretend mach-o".to_vec();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar_of("cloudflared", &binary)).unwrap();
    let archive = gz.finish().unwrap();
    let asset = fake_asset(Packed::Tgz, &archive, &binary);
    install(&path, &asset, |_| Ok(archive.clone())).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), binary);

    // The archive matches but what is in it doesn't: refused.
    let other = fake_asset(Packed::Tgz, &archive, b"something else");
    let _ = std::fs::remove_file(&path);
    let problem = install(&path, &other, |_| Ok(archive.clone())).unwrap_err();
    assert!(
        problem.to_string().contains("isn't the one OmniMem pins"),
        "{problem}"
    );
    assert!(!path.exists());

    assert!(untar_one(&tar_of("./cloudflared", b"x"), "cloudflared").is_ok());
    assert!(untar_one(&tar_of("other", b"x"), "cloudflared").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cloudflared_path_comes_first_and_must_be_a_file() {
    let dir = scratch("setting");
    let program = dir.join("my-cloudflared");
    std::fs::write(&program, "").unwrap();
    let _env = crate::TestEnv::set(&[(CLOUDFLARED_PATH, Some(program.as_os_str()))]);
    let found = find(&dir).unwrap();
    assert_eq!(found.program, program);
    assert_eq!(found.source, Source::Setting);
    assert!(found.describe().contains("CLOUDFLARED_PATH"));
    drop(_env);
    let _env = crate::TestEnv::set(&[
        (CLOUDFLARED_PATH, Some(dir.join("nope").as_os_str())),
        ("FLATPAK_ID", None),
    ]);
    let problem = find(&dir).unwrap_err().to_string();
    assert!(problem.contains("isn't a file"), "{problem}");
    drop(_env);
    // In the Flatpak the machine's programs are out of sight, and it says so.
    let _env = crate::TestEnv::set(&[
        (
            CLOUDFLARED_PATH,
            Some(dir.join("on-the-machine").as_os_str()),
        ),
        ("FLATPAK_ID", Some("com.squarecows.OmniMem".as_ref())),
    ]);
    let problem = find(&dir).unwrap_err().to_string();
    assert!(problem.contains("sandbox can't see"), "{problem}");
    assert!(
        problem.contains("leave CLOUDFLARED_PATH empty"),
        "{problem}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_log_says_when_it_is_connected_and_why_it_stopped() {
    let mut log = Log::default();
    let line = |level: &str, message: &str| {
        format!(r#"{{"level":"{level}","message":"{message}","time":"2026-12-09T15:29:51Z"}}"#)
    };
    assert_eq!(log.read(&line("info", "Starting tunnel")), None);
    assert_eq!(log.read("   "), None);
    assert_eq!(log.read("not json at all"), None);
    assert_eq!(
        log.read(&line("info", "Registered tunnel connection")),
        Some(Phase::Connected)
    );
    assert_eq!(
        log.read(&line("info", "Registered tunnel connection")),
        Some(Phase::Connected)
    );
    assert_eq!(
        log.read(&line("info", "Unregistered tunnel connection")),
        None
    );
    assert_eq!(
        log.read(&line("info", "Unregistered tunnel connection")),
        Some(Phase::Starting)
    );
    log.read(
        r#"{"level":"error","message":"Register tunnel error from server side","error":"Failed to get tunnel"}"#,
    );
    assert_eq!(
        log.last_error.as_deref(),
        Some("Register tunnel error from server side: Failed to get tunnel")
    );
}

#[test]
fn the_config_file_keeps_any_other_from_being_read() {
    let dir = scratch("config");
    let path = write_config(&dir).unwrap();
    assert_eq!(path, config_path(&dir));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("no-autoupdate: true"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stand-in `cloudflared`: a shell script that records how it was run.
#[cfg(unix)]
fn fake(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("cloudflared");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$$\" >>\"{runs}\"\nprintf '%s\\n' \"$*\" >\"{args}\"\nprintf '%s' \"$TUNNEL_TOKEN\" >\"{token}\"\n{body}\n",
            runs = dir.join("runs").display(),
            args = dir.join("args").display(),
            token = dir.join("token").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
fn runs(dir: &Path) -> Vec<u32> {
    std::fs::read_to_string(dir.join("runs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(unix)]
async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_running_cloudflared_is_connected_then_stopped_with_nothing_left() {
    let dir = scratch("supervise-up");
    let program = fake(
        &dir,
        r#"echo '{"level":"info","message":"Registered tunnel connection"}' >&2
exec sleep 30"#,
    );
    let mut launch = launch(program);
    launch.pid_file = Some(dir.join("cloudflared.pid"));
    let phases = Arc::new(Mutex::new(Vec::new()));
    let stop = CancellationToken::new();
    let running = tokio::spawn({
        let (phases, stop) = (phases.clone(), stop.clone());
        async move {
            supervise(&launch, &stop, &|phase| phases.lock().unwrap().push(phase)).await;
        }
    });
    until("connected", || {
        phases.lock().unwrap().contains(&Phase::Connected)
    })
    .await;
    let pid = runs(&dir)[0];
    assert!(alive(pid));
    assert!(dir.join("cloudflared.pid").exists());
    // The token went in the environment, the arguments are as built.
    assert_eq!(std::fs::read_to_string(dir.join("token")).unwrap(), TOKEN);
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    assert!(args.contains("run --url http://127.0.0.1:41234") && !args.contains(TOKEN));

    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
    until("the process to go", || !alive(pid)).await;
    assert!(!dir.join("cloudflared.pid").exists());
    assert_eq!(runs(&dir).len(), 1, "not started again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn a_cloudflared_that_exits_is_reported_and_started_again() {
    let dir = scratch("supervise-exit");
    let program = fake(
        &dir,
        r#"echo '{"level":"error","message":"Register tunnel error from server side","error":"Failed to get tunnel"}' >&2
exit 1"#,
    );
    let phases = Arc::new(Mutex::new(Vec::new()));
    let stop = CancellationToken::new();
    let running = tokio::spawn({
        let (phases, stop, launch) = (phases.clone(), stop.clone(), launch(program));
        async move {
            supervise(&launch, &stop, &|phase| phases.lock().unwrap().push(phase)).await;
        }
    });
    until("three runs", || runs(&dir).len() >= 3).await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
    let phases = phases.lock().unwrap();
    let problem = phases
        .iter()
        .find_map(|p| match p {
            Phase::Problem(problem) => Some(problem.clone()),
            _ => None,
        })
        .unwrap();
    assert!(problem.contains("Failed to get tunnel"), "{problem}");
    assert!(!phases.contains(&Phase::Connected));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn one_that_cant_start_is_a_problem_not_a_panic() {
    let stop = CancellationToken::new();
    let phases = Arc::new(Mutex::new(Vec::new()));
    let running = tokio::spawn({
        let (phases, stop) = (phases.clone(), stop.clone());
        async move {
            let launch = launch(PathBuf::from("/nonexistent/cloudflared"));
            supervise(&launch, &stop, &|phase| phases.lock().unwrap().push(phase)).await;
        }
    });
    until("a problem", || {
        phases
            .lock()
            .unwrap()
            .iter()
            .any(|p| matches!(p, Phase::Problem(why) if why.contains("could not start")))
    })
    .await;
    stop.cancel();
    running.await.unwrap();
}

#[cfg(unix)]
#[test]
fn a_cloudflared_an_earlier_omnimem_left_is_ended() {
    let dir = scratch("leftover");
    let program = fake(&dir, "exec sleep 30");
    // Started by "an earlier OmniMem", with its pid kept. The fake runs as
    // `sleep` by then, so ps names it sleep: only a cloudflared is ended.
    let mut child = std::process::Command::new(&program).spawn().unwrap();
    let pid_file = dir.join("cloudflared.pid");
    std::fs::write(&pid_file, child.id().to_string()).unwrap();
    end_leftover(&pid_file);
    assert!(!pid_file.exists());
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "not a cloudflared: left alone"
    );
    child.kill().unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
