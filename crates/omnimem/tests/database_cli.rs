//! Which database and settings file a command works on, what it says when
//! there is none, and what `serve` refuses before it opens anything.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use omnimem_store::{Fields, Store};

/// A scratch folder that is also the home folder the binary sees, so nothing
/// of the machine running the tests is looked for, let alone read.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-cli-database-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The binary with an empty settings file named; `without_settings`
    /// takes that away again.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.path("empty.env"))
            .env("HOME", &self.0)
            .env("HF_HUB_OFFLINE", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        for name in [
            "OMNIMEM_DB",
            "OMNIMEM_LOG",
            "XDG_DATA_HOME",
            "FLATPAK_ID",
            "MCP_HOST",
            "MCP_PORT",
            "MCP_AUTH_TOKEN",
            "MCP_TLS_CERT",
            "MCP_TLS_KEY",
            "MCP_ACME_DOMAIN",
            "OAUTH_ENABLED",
            "ANTHROPIC_API_KEY",
            "MISTRAL_API_KEY",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn run(&self, db: &Path, args: &[&str]) -> Output {
        finish(self.command().arg("--db").arg(db).args(args))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run a command that is expected to end by itself, and stop it if it
/// doesn't: a `serve` that wrongly started would otherwise run for ever.
fn finish(command: &mut Command) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the command was still running after two minutes");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// What a command that found no database said, after checking that it failed.
fn refusal(output: &Output) -> String {
    assert!(!output.status.success());
    let said = stderr(output);
    assert!(said.contains("there's no OmniMem database at"), "{said}");
    said
}

#[cfg(not(feature = "desktop"))]
#[test]
fn with_no_command_it_prints_the_help_and_exits_2() {
    let scratch = Scratch::new("help");
    let out = finish(&mut scratch.command());
    assert_eq!(out.status.code(), Some(2));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        help.contains("Usage: omnimem [OPTIONS] [COMMAND]"),
        "{help}"
    );
    for command in ["serve", "import", "export", "stats", "admin-link"] {
        assert!(
            help.lines()
                .any(|line| line.trim_start().starts_with(command)),
            "{help}"
        );
    }
    assert!(out.stderr.is_empty(), "{}", stderr(&out));
}

#[test]
fn a_command_on_a_store_refuses_to_start_an_empty_one() {
    let scratch = Scratch::new("missing");
    let db = scratch.path("missing.db");
    let backup = scratch.path("backup.json");
    let plain: [&[&str]; 7] = [
        &["stats"],
        &["audit"],
        &["contradictions"],
        &["trust", "list"],
        &["search", "tides"],
        &["rss", "--dry-run"],
        &["export", backup.to_str().unwrap()],
    ];
    for args in plain {
        let said = refusal(&scratch.run(&db, args));
        assert!(
            said.trim_end()
                .ends_with("Point at yours with --db <file> or OMNIMEM_DB"),
            "{args:?}: {said}"
        );
        assert!(
            said.contains(&format!("{} (from --db or OMNIMEM_DB)", db.display())),
            "{args:?}: {said}"
        );
    }
    // The ones that could start one say how.
    let hinted: [(&[&str], &str); 4] = [
        (&["admin-link"], "or start the server once first"),
        (
            &["import", backup.to_str().unwrap()],
            "or pass --create to start a new one there",
        ),
        (&["logs", "daydream"], "or start OmniMem once first"),
        (&["logs", "signals"], "or start OmniMem once first"),
    ];
    for (args, hint) in hinted {
        let said = refusal(&scratch.run(&db, args));
        assert!(said.trim_end().ends_with(hint), "{args:?}: {said}");
    }
    assert!(!db.exists(), "a refused command made a database");
    assert!(!backup.exists());

    // Chosen by the environment, it is named the same way.
    let out = finish(scratch.command().env("OMNIMEM_DB", &db).arg("stats"));
    assert!(refusal(&out).contains(&format!("{} (from --db or OMNIMEM_DB)", db.display())));
}

#[cfg(unix)]
#[test]
fn a_database_that_cannot_be_reached_is_not_called_missing() {
    let scratch = Scratch::new("unreachable");
    // A path through a file: looking there fails, rather than finding nothing.
    let db = scratch.path("empty.env").join("omnimem.db");
    let out = scratch.run(&db, &["stats"]);
    assert!(!out.status.success());
    let said = stderr(&out);
    assert!(
        said.contains(&format!(
            "can't reach the database at {} (from --db or OMNIMEM_DB)",
            db.display()
        )),
        "{said}"
    );
    assert!(said.contains("sudo -u omnimem omnimem"), "{said}");
    assert!(!said.contains("there's no OmniMem database"), "{said}");
}

#[test]
fn the_settings_file_names_the_database_unless_the_command_does() {
    let scratch = Scratch::new("settings");
    let db = scratch.path("from-the-file.db");
    let settings = scratch.path("server.env");
    std::fs::write(
        &settings,
        format!(
            "# where the service keeps it\nOMNIMEM_DB={}  # not the default\n",
            db.display()
        ),
    )
    .unwrap();
    let stats = |db: Option<&Path>| {
        let mut command = scratch.command();
        command.env("OMNIMEM_ENV_FILE", &settings);
        if let Some(db) = db {
            command.arg("--db").arg(db);
        }
        finish(command.arg("stats"))
    };
    let said = refusal(&stats(None));
    assert!(
        said.contains(&format!(
            "{} (from OMNIMEM_DB in {})",
            db.display(),
            settings.display()
        )),
        "{said}"
    );

    let mut content = Fields::new();
    content.insert("content".to_owned(), "found through the file".to_owned());
    Store::open(&db)
        .unwrap()
        .set_fields("mem:knowledge:one", &content)
        .unwrap();
    let found = stats(None);
    assert!(found.status.success(), "{}", stderr(&found));
    let shown = String::from_utf8_lossy(&found.stdout).into_owned();
    assert!(
        shown
            .lines()
            .any(|line| line.split_whitespace().collect::<Vec<_>>() == ["knowledge", "1", "0"]),
        "{shown}"
    );

    // --db wins over the file.
    let other = scratch.path("other.db");
    let said = refusal(&stats(Some(&other)));
    assert!(
        said.contains(&format!("{} (from --db or OMNIMEM_DB)", other.display())),
        "{said}"
    );
}

#[test]
fn a_settings_file_named_explicitly_has_to_be_readable() {
    let scratch = Scratch::new("named");
    let db = scratch.path("omnimem.db");
    drop(Store::open(&db).unwrap());
    let missing = scratch.path("gone.env");
    let out = finish(
        scratch
            .command()
            .env("OMNIMEM_ENV_FILE", &missing)
            .arg("--db")
            .arg(&db)
            .arg("stats"),
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "it carried on without its settings");
    assert!(
        stderr(&out).contains(&format!("reading OMNIMEM_ENV_FILE ({})", missing.display())),
        "{}",
        stderr(&out)
    );
}

/// Without `OMNIMEM_ENV_FILE`, a command looks for the server package's
/// settings and data first on Linux. Where the machine running the tests
/// has them, what follows would read them, so it doesn't run.
fn a_server_is_installed_here() -> bool {
    let installed = cfg!(target_os = "linux")
        && (Path::new("/etc/omnimem/omnimem.env").exists()
            || Path::new("/var/lib/omnimem").is_dir());
    if installed {
        eprintln!("skipping: OmniMem's server package is installed on this machine");
    }
    installed
}

#[cfg(unix)]
#[test]
fn with_no_settings_file_named_the_desktop_apps_is_read() {
    if a_server_is_installed_here() {
        return;
    }
    let scratch = Scratch::new("desktop");
    let stats = |log: Option<&str>| {
        let mut command = scratch.command();
        command.env_remove("OMNIMEM_ENV_FILE");
        if let Some(level) = log {
            command.env("OMNIMEM_LOG", level);
        }
        finish(command.arg("stats"))
    };

    // Nothing there yet: the database would be in the app's data folder,
    // which is under the home folder.
    let said = refusal(&stats(None));
    let (path, _) = said
        .split_once("there's no OmniMem database at ")
        .unwrap()
        .1
        .split_once(" (from the desktop app's data folder)")
        .unwrap_or_else(|| panic!("{said}"));
    let data = Path::new(path).parent().unwrap().to_path_buf();
    assert_eq!(Path::new(path), data.join("omnimem.db"));
    assert!(data.starts_with(&scratch.0), "{}", data.display());

    // The app's settings file is found there, and says where the database is.
    let db = scratch.path("moved.db");
    std::fs::create_dir_all(&data).unwrap();
    let settings = data.join("omnimem.env");
    std::fs::write(&settings, format!("OMNIMEM_DB={}\n", db.display())).unwrap();
    let said = refusal(&stats(None));
    assert!(
        said.contains(&format!(
            "{} (from OMNIMEM_DB in {})",
            db.display(),
            settings.display()
        )),
        "{said}"
    );
    // An empty OMNIMEM_ENV_FILE names nothing.
    let empty = finish(scratch.command().env("OMNIMEM_ENV_FILE", "").arg("stats"));
    assert!(refusal(&empty).contains(&format!("{} (from OMNIMEM_DB in", db.display())));

    // One that is there but can't be read is said, and the command carries
    // on without it.
    std::fs::remove_file(&settings).unwrap();
    std::fs::create_dir(&settings).unwrap();
    let unread = stats(None);
    let said = refusal(&unread);
    assert!(
        said.contains(&format!("can't read {} (", settings.display()))
            && said.contains("so its settings don't apply to this command"),
        "{said}"
    );
    assert!(
        said.contains("(from the desktop app's data folder)"),
        "{said}"
    );
    let quiet = refusal(&stats(Some("error")));
    assert!(!quiet.contains("can't read"), "{quiet}");
}

#[test]
fn a_hook_is_never_failed_by_a_missing_database() {
    let scratch = Scratch::new("hook");
    let db = scratch.path("missing.db");
    for args in [&["hook"][..], &["hook", "session-start"]] {
        let out = scratch.run(&db, args);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(
            out.stdout.is_empty(),
            "a hook with no store answers nothing"
        );
        assert!(
            stderr(&out).starts_with("omnimem hook: there's no OmniMem database at"),
            "{}",
            stderr(&out)
        );
    }
    assert!(!db.exists());
}

#[test]
fn serve_refuses_what_would_be_unsafe_before_it_opens_anything() {
    let scratch = Scratch::new("serve");
    let db = scratch.path("omnimem.db");
    let serve = |env: &[(&str, &str)]| {
        let mut command = scratch.command();
        for (name, value) in env {
            command.env(name, value);
        }
        let out = finish(command.arg("--db").arg(&db).arg("serve"));
        assert!(!out.status.success());
        assert!(!db.exists(), "a refused server made a database");
        stderr(&out)
    };

    // Open to other machines with nothing to keep them out.
    let said = serve(&[("MCP_HOST", "0.0.0.0")]);
    assert!(
        said.contains(
            "Error: refusing to start: MCP_HOST=0.0.0.0 is not loopback but no authentication is configured"
        ),
        "{said}"
    );
    // A server logs at info unless told otherwise, so the failure is there too.
    assert!(
        said.contains("ERROR") && said.contains("services failed"),
        "{said}"
    );
    let quiet = serve(&[("MCP_HOST", "0.0.0.0"), ("OMNIMEM_LOG", "off")]);
    assert!(quiet.contains("refusing to start"), "{quiet}");
    assert!(!quiet.contains("services failed"), "{quiet}");

    // The settings file it was pointed at counts as much as the environment.
    let settings = scratch.path("server.env");
    std::fs::write(&settings, "MCP_HOST=0.0.0.0  # every interface\n").unwrap();
    let said = serve(&[("OMNIMEM_ENV_FILE", settings.to_str().unwrap())]);
    assert!(said.contains("MCP_HOST=0.0.0.0 is not loopback"), "{said}");

    // Half of HTTPS is not plain HTTP.
    let said = serve(&[("MCP_TLS_CERT", "/etc/ssl/omnimem.pem")]);
    assert!(
        said.contains("refusing to start: MCP_TLS_CERT is set without MCP_TLS_KEY"),
        "{said}"
    );
}
