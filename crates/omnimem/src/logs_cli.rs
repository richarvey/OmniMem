//! `omnimem logs`: read session logs in, see what a read would find, and
//! list where each client keeps them.
//!
//! Everything printed here is a count, a path or a rule's name. Nothing a
//! session said is ever printed, by `scan` least of all: it shows what the
//! gate would take out, never the thing itself.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use omnimem_engine::logs::{ImportOptions, LogError, LogImport, LogScan, scan_gate, scan_path};
use omnimem_store::Origin;
use omnimem_transcripts::Client;

#[derive(Subcommand)]
pub(crate) enum LogsCommand {
    /// Read session logs into OmniMem: a file, a folder of them, one
    /// client's own logs (--client) or every client's (--all). Each goes
    /// through the scrub gate first, and a log already read is carried on
    /// from where it was left.
    Import {
        /// A log file, or a folder to look for them in.
        #[arg(conflicts_with = "all")]
        path: Option<PathBuf>,
        /// The client whose logs these are: with a path, how to read it;
        /// alone, read that client's own folders. See `omnimem logs sources`.
        #[arg(long)]
        client: Option<String>,
        /// Every client OmniMem can read (those DAYDREAM_SOURCES allows).
        #[arg(long, conflicts_with = "client")]
        all: bool,
        /// File the sessions under this project. Defaults to OMNIMEM_PROJECT,
        /// then each session's own folder name.
        #[arg(long)]
        project: Option<String>,
        /// One JSON object instead of the summary.
        #[arg(long)]
        json: bool,
    },
    /// A dry run: put a log through the scrub gate and say what it finds,
    /// per rule. Nothing is imported and no database is opened. It uses the
    /// built-in rules and your settings; rules added in the settings panel
    /// apply when a log is imported.
    Scan {
        /// A log file, or a folder to look for them in.
        path: PathBuf,
        /// The client whose format it is, when it isn't recognised.
        #[arg(long)]
        client: Option<String>,
        /// One JSON object instead of the summary.
        #[arg(long)]
        json: bool,
    },
    /// Daydream now: read what is new in every client's logs, then suggest
    /// what has turned up in enough sessions to be worth remembering. Each
    /// suggestion is a candidate for you to confirm or reject (`omnimem
    /// trust list`, or the settings panel); nothing is believed until you do.
    Daydream {
        /// Don't read any logs first: work from what has been read already.
        #[arg(long)]
        no_import: bool,
        /// One JSON object instead of the summary.
        #[arg(long)]
        json: bool,
    },
    /// Where each client keeps its sessions on this machine, and what has
    /// been read from them.
    Sources {
        /// One JSON array instead of the table.
        #[arg(long)]
        json: bool,
    },
    /// What daydream has noticed in the sessions read so far, as counts:
    /// which detector, why the call failed, and whether the client's log
    /// recorded the failure or it was read from the call's own output (a
    /// test whose exit status a pipe hid, a CI run that failed). Counts
    /// only: nothing from a session is printed.
    Signals {
        /// One JSON object instead of the table.
        #[arg(long)]
        json: bool,
    },
}

fn client(name: Option<&str>) -> Result<Option<Client>> {
    name.map(|name| {
        Client::parse(name).ok_or_else(|| {
            let known: Vec<&str> = Client::ALL.iter().map(|c| c.id()).collect();
            anyhow!(
                "{name:?} isn't a client OmniMem knows. Use one of: {}",
                known.join(", ")
            )
        })
    })
    .transpose()
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn print_findings(
    findings: &std::collections::BTreeMap<String, u64>,
    dropped: u64,
    quarantined: usize,
) {
    if findings.is_empty() {
        println!("the scrub gate found nothing to take out");
    } else {
        let total: u64 = findings.values().sum();
        println!("the scrub gate took out {total}:");
        for (rule, count) in findings {
            println!("  {count:>6}  {rule}");
        }
    }
    if dropped > 0 {
        println!(
            "{dropped} turns or tool outputs were dropped whole (a private key, or a .env file)"
        );
    }
    if quarantined == 1 {
        println!("1 session is held for you to look at before anything is learned from it");
    } else if quarantined > 1 {
        println!(
            "{quarantined} sessions are held for you to look at before anything is learned from them"
        );
    }
}

fn print_errors(errors: &[LogError]) {
    for error in errors {
        eprintln!("{}: {}", error.path, error.message);
    }
}

fn print_import(done: &LogImport) {
    let sessions = done.sessions_new + done.sessions_updated + done.sessions_appended;
    println!(
        "read {} ({:.1} MB): {}, {}",
        plural(done.files, "file", "files"),
        done.bytes_read as f64 / 1e6,
        plural(sessions, "session", "sessions"),
        plural(done.turns, "turn", "turns"),
    );
    if done.sessions_appended > 0 {
        println!(
            "  {} carried on from where they were left",
            done.sessions_appended
        );
    }
    if done.sessions_updated > 0 {
        println!(
            "  {} read again from the start (the log had changed)",
            done.sessions_updated
        );
    }
    if done.files_unchanged + done.sessions_unchanged > 0 {
        println!(
            "  {} and {} hadn't changed and were left alone",
            plural(done.files_unchanged, "file", "files"),
            plural(done.sessions_unchanged, "session", "sessions")
        );
    }
    if done.skipped_lines > 0 {
        println!(
            "  {} couldn't be read and were skipped",
            plural(done.skipped_lines, "line", "lines")
        );
    }
    print_findings(&done.findings, done.dropped_segments, done.quarantined);
    println!("{} found", plural(done.signals, "signal", "signals"));
}

fn print_scan(scan: &LogScan) {
    let formats: Vec<String> = scan
        .formats
        .iter()
        .map(|(client, files)| format!("{client} ({files})"))
        .collect();
    println!(
        "scanned {} ({:.1} MB): {}, {}, {}",
        plural(scan.files, "file", "files"),
        scan.bytes_read as f64 / 1e6,
        plural(scan.sessions, "session", "sessions"),
        plural(scan.turns, "turn", "turns"),
        plural(scan.tool_calls, "tool call", "tool calls"),
    );
    if !formats.is_empty() {
        println!("read as: {}", formats.join(", "));
    }
    if scan.skipped_lines > 0 {
        println!(
            "{} couldn't be read and were skipped",
            plural(scan.skipped_lines, "line", "lines")
        );
    }
    print_findings(&scan.findings, scan.dropped_segments, scan.quarantined);
    println!("nothing was imported");
}

/// `omnimem logs scan`, which needs no database.
pub(crate) fn scan(path: &Path, client_name: Option<&str>, json: bool) -> Result<()> {
    let client = client(client_name)?;
    let gate = scan_gate().map_err(|e| anyhow!("{e}"))?;
    let scan = scan_path(path, client, &gate);
    if json {
        println!("{}", serde_json::to_string_pretty(&scan)?);
    } else {
        print_scan(&scan);
        print_errors(&scan.errors);
    }
    if scan.files == 0 && !scan.errors.is_empty() {
        bail!("nothing could be read");
    }
    Ok(())
}

/// Daydream now. It needs the embedding model: a suggestion is a memory,
/// which has to be searchable, and corrections are grouped by what they say.
pub(crate) fn daydream(engine: &omnimem_engine::Engine, no_import: bool, json: bool) -> Result<()> {
    let done = engine
        .daydream_now(!no_import)
        .map_err(|e| anyhow!("{e}"))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&done)?);
        return Ok(());
    }
    if let Some(imported) = &done.imported {
        print_import(imported);
        print_errors(&imported.errors);
    }
    if done.suggestions.is_empty() {
        println!("nothing new to suggest");
    }
    for suggestion in &done.suggestions {
        println!(
            "suggested: {} for {}, seen in {} ({})  {}",
            suggestion.kind.replace('_', " "),
            if suggestion.project.is_empty() {
                "no project"
            } else {
                &suggestion.project
            },
            plural(suggestion.sessions, "session", "sessions"),
            suggestion.clients.join(", "),
            suggestion.key,
        );
    }
    if done.waiting > 0 {
        println!(
            "{} seen so far in too few sessions to suggest",
            plural(done.waiting, "pattern", "patterns")
        );
    }
    if !done.suggestions.is_empty() {
        println!("They are candidates until you confirm them: omnimem trust list");
    }
    Ok(())
}

/// `logs sources` where OmniMem has no database yet: where each client keeps
/// its sessions and what is there, which needs none.
pub(crate) fn sources_without_a_store(json: bool) -> Result<()> {
    print_sources(omnimem_engine::logs::discover_log_sources(), json)
}

fn print_noticed(noticed: &omnimem_engine::propose::Noticed, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(noticed)?);
        return Ok(());
    }
    println!(
        "{} read, {} with something noticed in them. {} made, {} waiting for you.",
        plural(noticed.sessions, "session", "sessions"),
        noticed.sessions_with_signals,
        plural(noticed.suggested, "suggestion", "suggestions"),
        noticed.waiting,
    );
    if noticed.rows.is_empty() {
        return Ok(());
    }
    println!();
    println!(
        "{:<16} {:<18} {:<12} {:>8} {:>9}",
        "noticed", "why it failed", "known from", "signals", "sessions"
    );
    for row in &noticed.rows {
        println!(
            "{:<16} {:<18} {:<12} {:>8} {:>9}",
            row.detector,
            if row.error_class.is_empty() {
                "-"
            } else {
                &row.error_class
            },
            // The client's log recorded it, or its own output gave it away.
            if row.read_from == "output" {
                "its output"
            } else {
                "the log"
            },
            row.signals,
            row.sessions,
        );
    }
    Ok(())
}

fn print_sources(sources: Vec<omnimem_engine::logs::LogSource>, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&sources)?);
        return Ok(());
    }
    for source in sources {
        let how = match (source.reads_files, source.allowed) {
            (false, _) => "no files to read: by upload, or from the agent itself",
            (true, false) => "left out by DAYDREAM_SOURCES",
            (true, true) => "",
        };
        println!(
            "{:<16} {:<18} {} recorded{}{}",
            source.client,
            source.label,
            plural(source.sessions, "session", "sessions"),
            if source.quarantined > 0 {
                format!(", {} held", source.quarantined)
            } else {
                String::new()
            },
            if how.is_empty() {
                String::new()
            } else {
                format!("  ({how})")
            },
        );
        for root in source.roots {
            let state = match (root.exists, root.enabled) {
                (false, _) => "not there".to_owned(),
                (true, false) => "switched off".to_owned(),
                (true, true) => plural(root.files, "log", "logs"),
            };
            println!("    {}  ({state})", root.path);
        }
    }
    Ok(())
}

/// The other two, on the database.
pub(crate) fn run(db: &Path, command: LogsCommand) -> Result<()> {
    let engine = crate::hook::open_engine_without_embedder(db)?;
    match command {
        LogsCommand::Daydream { .. } => unreachable!("handled with the embedding model loaded"),
        LogsCommand::Scan { .. } => unreachable!("handled before a database is looked for"),
        LogsCommand::Sources { json } => {
            print_sources(engine.log_sources().map_err(|e| anyhow!("{e}"))?, json)
        }
        LogsCommand::Signals { json } => print_noticed(
            &engine.daydream_noticed().map_err(|e| anyhow!("{e}"))?,
            json,
        ),
        LogsCommand::Import {
            path,
            client: client_name,
            all,
            project,
            json,
        } => {
            let client = client(client_name.as_deref())?;
            let from_env =
                omnimem_core::env::var("OMNIMEM_PROJECT").filter(|p| !p.trim().is_empty());
            let project = project.or(from_env);
            let options = ImportOptions {
                project: project.as_deref(),
                client,
                ..ImportOptions::new(Origin::Disk)
            };
            let done = match (&path, client, all) {
                (Some(path), _, _) => {
                    if !path.exists() {
                        bail!("there's nothing at {}", path.display());
                    }
                    engine.import_log_path(path, &options)
                }
                (None, Some(client), _) => engine.import_client_logs(client, &options),
                (None, None, true) => engine.import_all_logs(&options),
                (None, None, false) => bail!("say what to read: a path, --client <name> or --all"),
            }
            .map_err(|e| anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&done)?);
            } else {
                print_import(&done);
                print_errors(&done.errors);
            }
            if done.files + done.files_unchanged == 0 && !done.errors.is_empty() {
                bail!("nothing could be read");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, client, plural};

    #[test]
    fn a_client_is_known_by_its_id_and_an_unknown_one_is_told_which_there_are() {
        assert_eq!(client(None).unwrap(), None);
        assert_eq!(
            client(Some("claude-code")).unwrap(),
            Some(Client::ClaudeCode)
        );
        let refused = client(Some("netscape")).unwrap_err().to_string();
        let (said, offered) = refused.split_once(" Use one of: ").unwrap();
        assert_eq!(said, r#""netscape" isn't a client OmniMem knows."#);
        // Everything it offers is something it takes, and nothing is left out.
        let offered: Vec<&str> = offered.split(", ").collect();
        assert_eq!(offered.len(), Client::ALL.len());
        for (id, known) in offered.iter().zip(Client::ALL) {
            assert_eq!(client(Some(id)).unwrap(), Some(known), "{id}");
        }
    }

    #[test]
    fn a_count_is_followed_by_one_thing_or_several() {
        assert_eq!(plural(0, "session", "sessions"), "0 sessions");
        assert_eq!(plural(1, "session", "sessions"), "1 session");
        assert_eq!(plural(2, "tool call", "tool calls"), "2 tool calls");
    }
}
