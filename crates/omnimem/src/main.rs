//! The OmniMem binary.
//!
//! `serve` runs the MCP server; the other commands bring a 6.x backup across
//! and inspect the store. `serve` also runs the enrichment
//! worker and the RSS scheduler; `rss` runs one ingestion cycle by hand.

// With the desktop app built in, Windows starts it as a windowed program, so
// launching it from the Start menu doesn't open a console behind it. Commands
// run from a terminal borrow that terminal's console instead (see main).
#![cfg_attr(all(windows, feature = "desktop"), windows_subsystem = "windows")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use chrono::TimeZone;
use clap::{Parser, Subcommand};
mod healthcheck;
mod hook;
mod in_person;
mod install_hooks;
mod logs_cli;
mod trust_cli;

use omnimem_app::{data_dir, feeds_path, load_embedder, open_engine, run_services};
use omnimem_core::env::{install_overlay, parse_settings};
use omnimem_core::{Namespace, TextEmbedder};
use omnimem_rss::{Ingester, RssConfig};
use omnimem_settings::{
    PRINTED_CODE_LIFETIME, Panel, SettingsFileSecrets, StaticOverhead, mint_sign_in_code,
    sign_in_url,
};
use omnimem_store::{SearchFilter, Store, read_backup, write_backup};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "omnimem",
    version,
    about = "Self-hosted semantic memory for AI agents"
)]
struct Cli {
    /// SQLite database file. Defaults to OMNIMEM_DB from the settings file,
    /// then on Linux to /var/lib/omnimem/omnimem.db where the server package
    /// is installed, then to omnimem.db in the desktop app's data folder.
    #[arg(long, env = "OMNIMEM_DB", global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

/// What `omnimem cloud` does.
#[derive(Subcommand, Debug)]
enum CloudAction {
    /// Enrol this instance with a code from the OmniMem Cloud dashboard. It
    /// makes a key that stays on this machine and sends the public half.
    Enrol {
        /// The code, as the dashboard shows it: 7KQM-2XWP-9HRT.
        code: String,
        /// A name for this instance in the dashboard.
        #[arg(long)]
        label: Option<String>,
    },
    /// Whether this instance is enrolled, and as what.
    Status,
    /// Print exactly what is reported each hour, without sending it.
    Report,
    /// Leave OmniMem Cloud: it forgets this instance, and the key is deleted.
    Leave,
    /// Backups kept by OmniMem Cloud, sealed here with a key it never sees.
    Backup {
        #[command(subcommand)]
        action: BackupAction,
    },
}

/// What `omnimem telepathy` does.
#[derive(Subcommand, Debug)]
enum TelepathyAction {
    /// Join: keep this machine in step with your others in its OmniMem
    /// Cloud group. Needs the instance enrolled, and the backup key, which
    /// the sync key comes from: with --code-stdin it is taken from your
    /// recovery code, as on your other machines. Every memory here is
    /// queued to go to them.
    Join {
        /// Read the recovery code from standard input, so it stays out of
        /// the shell's history and the process list.
        #[arg(long, conflicts_with = "pair")]
        code_stdin: bool,
        /// Take the key from another machine of the group instead, with the
        /// code `omnimem telepathy pair` shows there.
        #[arg(long, value_name = "CODE")]
        pair: Option<String>,
    },
    /// Show a short code that lets another machine in this group join
    /// without the recovery code (`omnimem telepathy join --pair <code>`
    /// there). Good for ten minutes and one machine. It gives the backup key,
    /// so the other machine is set up exactly as with the recovery code.
    Pair {
        /// Give only the key telepathy uses, not the backup key: the other
        /// machine syncs and can open no backup.
        #[arg(long)]
        sync_key_only: bool,
    },
    /// Whether this machine has joined, its group, whether telepathy is on
    /// there, the machines, how far it has got, what is waiting to go, and
    /// the conflicts waiting for you.
    Status,
    /// Sync now: send what is waiting and read what your other machines
    /// sent, without waiting for the next turn, and say how many changes
    /// went each way. The running OmniMem does it (the desktop app or
    /// `omnimem serve`), so it has to be running.
    Sync,
    /// Settle a conflict `status` lists, taking one machine's side of it:
    /// the trust it set, or how it resolved a contradiction. It goes to
    /// every machine as a change made after both. (A skill's body is
    /// chosen in the settings panel, which can show both.)
    Settle {
        /// `trust` or `resolution`, as `status` lists it.
        kind: String,
        /// The memory (for a resolution, the first of the pair).
        key: String,
        /// Which side, by its number in `status`.
        side: usize,
        /// The other memory of a contradiction's pair.
        #[arg(long)]
        other: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Settle every trust conflict `status` lists by keeping one machine's
    /// trust, confirmed once by typing how many. For the pile a join can
    /// leave when two machines held the same memories at different trust.
    SettleTrust {
        /// The machine whose trust stands: its name as `status` lists it
        /// (`this machine` for this one), or its instance id.
        #[arg(long)]
        keep: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Stop syncing. Every memory here stays as it is.
    Leave,
}

#[derive(Subcommand)]
enum BackupAction {
    /// Make this instance's backup key and print its recovery code, which is
    /// yours to keep: without it nobody can open a backup, us included.
    Setup {
        /// Take the key from a recovery code you kept, to restore or carry
        /// on the backups of an instance that was lost.
        #[arg(long)]
        code: Option<String>,
        /// Read the recovery code from standard input instead, so it stays
        /// out of the shell's history and the process list.
        #[arg(long, conflicts_with = "code")]
        code_stdin: bool,
    },
    /// Print the recovery code again.
    Code,
    /// Back up now, without waiting for the time set in the dashboard.
    Now,
    /// The backups OmniMem Cloud holds for your account.
    List,
    /// Fetch a backup, open it and restore it. What is here is backed up
    /// first. Without an id, the newest backup this instance's key opens.
    Restore {
        backup: Option<String>,
        /// Restore a backup file you downloaded, instead of fetching one.
        /// Needs no enrolment, only the backup key (`setup --code`).
        #[arg(long, conflicts_with = "backup")]
        file: Option<PathBuf>,
        /// Also put back the settings the backup carries, secrets among
        /// them, into this machine's settings file. They take effect when
        /// OmniMem is next started.
        #[arg(long)]
        settings: bool,
    },
    /// Save a backup to a file, still sealed, to keep or to carry to another
    /// machine. Without an id, the newest one.
    Download {
        backup: Option<String>,
        /// Where to write it. Defaults to omnimem-backup-<id>.ombak here.
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Replace the file if it is already there.
        #[arg(long)]
        force: bool,
    },
    /// Open a backup file into a folder: backup.json, which `omnimem import`
    /// reads, and settings.env. Both are plain, so mind where they go.
    Open {
        file: PathBuf,
        /// The folder to write into.
        #[arg(long, short, default_value = ".")]
        out: PathBuf,
        /// The recovery code, if this machine has no backup key.
        #[arg(long)]
        code: Option<String>,
        /// Read the recovery code from standard input instead.
        #[arg(long, conflicts_with = "code")]
        code_stdin: bool,
        /// Replace backup.json and settings.env if they are already there.
        #[arg(long)]
        force: bool,
    },
    /// Delete one backup from OmniMem Cloud, for good.
    Delete { backup: String },
    /// Delete this instance's backup key. Its backups then open only with
    /// the recovery code.
    ForgetKey,
}

// By hand, since `Setup` can hold a recovery code: only which action it is.
impl std::fmt::Debug for BackupAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Setup { .. } => "Setup",
            Self::Code => "Code",
            Self::Now => "Now",
            Self::List => "List",
            Self::Restore { .. } => "Restore",
            Self::Download { .. } => "Download",
            Self::Open { .. } => "Open",
            Self::Delete { .. } => "Delete",
            Self::ForgetKey => "ForgetKey",
        })
    }
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP server (streamable HTTP at /mcp). Configured by the 6.x
    /// environment variables: MCP_HOST, MCP_PORT, MCP_AUTH_TOKEN and friends.
    Serve,
    /// Run the MCP server for one client, on stdin and stdout, for a client
    /// that starts OmniMem itself. It serves the same tools from the same
    /// store as `serve`, and can run beside it or the desktop app. Nothing
    /// listens: there is no settings panel, and feeds aren't fetched.
    Stdio,
    /// Check that the configured local server answers /healthz over HTTP or HTTPS.
    Healthcheck,
    /// Import a backup (dump_to_file JSON, 6.x's or 7's), then re-embed every
    /// memory. RSS feeds in the file are added to the reading list, leaving
    /// any feed it already has as it is.
    Import {
        file: PathBuf,
        /// Skip embedding. Memories aren't searchable until embedded.
        #[arg(long)]
        no_embed: bool,
        /// Start a new database if there isn't one yet. Without it, import
        /// only adds to a database that already exists.
        #[arg(long)]
        create: bool,
    },
    /// Write every memory and log to a backup file in the 6.x format.
    Export {
        file: PathBuf,
        /// Put the RSS reading list (feeds.yml) in the backup too.
        #[arg(long)]
        feeds: bool,
        /// Put the audit log in the backup too. It can be large, and at
        /// AUDIT_LOG=full it holds memory text, so it is only included when
        /// asked for.
        #[arg(long)]
        audit: bool,
    },
    /// Show the audit log: who changed what, and when. By default
    /// (AUDIT_LOG=lifecycle) it records lifecycle changes; writes and full
    /// record more, and off records nothing. See docs/audit-log.md. Newest
    /// first.
    Audit {
        /// Only changes to this memory, project or skill key (or this
        /// suppressed topic).
        #[arg(long)]
        key: Option<String>,
        /// Only changes since this long ago (30m, 12h, 7d, 2w), or since this
        /// date or time (2026-11-03, 2026-11-03T14:30, UTC).
        #[arg(long)]
        since: Option<String>,
        /// Only changes by this actor: mcp, panel, hook, maintenance,
        /// enrichment, rss, cli or import.
        #[arg(long)]
        actor: Option<String>,
        /// Only this action, such as transition, forget, retag, remember or
        /// suppress.
        #[arg(long)]
        action: Option<String>,
        /// Most rows to show.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// One JSON object per line, with the full from and to.
        #[arg(long)]
        json: bool,
    },
    /// Memories linked as contradicting each other: the pairs still in
    /// dispute and the resolutions waiting for a person. With `resolve`,
    /// settle one, from a terminal.
    Contradictions {
        #[command(subcommand)]
        action: Option<ContradictionAction>,
        /// One JSON object instead of the lists.
        #[arg(long, global = true)]
        json: bool,
    },
    /// Facts and preferences OmniMem concluded that nobody has confirmed
    /// yet: list them, confirm them, or reject a memory that is wrong. Only a
    /// person can do this, here or in the settings panel, never an agent.
    Trust {
        #[command(subcommand)]
        action: trust_cli::TrustCommand,
    },
    /// Session logs: read them in (`import`), see what the scrub gate would
    /// take out of one without importing it (`scan`), and list where each
    /// client keeps them (`sources`). See docs/daydream.md.
    Logs {
        #[command(subcommand)]
        action: logs_cli::LogsCommand,
    },
    /// Record and vector counts per namespace.
    Stats,
    /// Nearest memories to a query by raw similarity, without recall's
    /// scoring (recency, experience, lifecycle) or its relevance floor.
    Search {
        query: String,
        #[arg(long, default_value = "episodic")]
        namespace: String,
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        /// Restrict to projects (repeatable).
        #[arg(long)]
        project: Vec<String>,
        /// Include archived memories.
        #[arg(long)]
        all_states: bool,
        /// Only memories true at this time: an ISO date, a timestamp or a
        /// phrase ("last March").
        #[arg(long)]
        valid_at: Option<String>,
        /// Only memories OmniMem believed at this time.
        #[arg(long)]
        known_at: Option<String>,
        /// One JSON object per line.
        #[arg(long)]
        json: bool,
    },
    /// Embed text and print the vector's first components.
    Embed { text: String },
    /// OmniMem Cloud, for an instance that runs in your own account: enrol
    /// it so the dashboard can see it is there and healthy. Nothing is sent
    /// anywhere until you enrol, and no memory is ever sent at all. See
    /// docs/cloud.md.
    Cloud {
        #[command(subcommand)]
        action: CloudAction,
    },
    /// Telepathy: keep this machine's memories in step with your other
    /// OmniMems through OmniMem Cloud, sealed here so the relay can't read
    /// them. Off until you join. See docs/telepathy.md.
    Telepathy {
        #[command(subcommand)]
        action: TelepathyAction,
    },
    /// Print a link that signs a browser in to the settings panel at /admin.
    /// It works once, within five minutes, so a server with no admin
    /// password can still be configured: in Docker, run it with
    /// `docker exec <container> omnimem admin-link`.
    AdminLink,
    /// Run the desktop app: OmniMem behind a tray or menu bar icon that opens
    /// the settings panel in the browser. What `omnimem` does when given no
    /// command.
    #[cfg(feature = "desktop")]
    Desktop {
        /// Build the tray, sign in to the settings panel over HTTP on a spare
        /// port, and exit, without starting the services.
        #[arg(long)]
        smoke_test: bool,
    },
    /// Answer a Claude Code PreToolUse hook (or OmniMem's OpenCode plugin,
    /// and Codex, which send the same JSON, with --agent vibe, Mistral
    /// Vibe's pre_tool hook, with --agent kiro, Kiro's PreToolUse hook,
    /// refused by exiting 2, or with --agent hermes, Hermes Agent's
    /// pre_tool_call hook): read the tool call on stdin and,
    /// if it proposes an approach this project already abandoned, deny it and
    /// explain what worked instead. Prints nothing when the call is fine, and
    /// stays quiet on any error, so work is never blocked by a sick store.
    /// See docs/claude-code-hook.md for the settings.json entry.
    ///
    /// With `session-start`, instead prints what this project already knows as
    /// the session's opening context: where the work stands, and what has been
    /// tried and abandoned.
    Hook {
        /// Which hook is calling. Defaults to the PreToolUse guard.
        #[arg(value_enum, default_value = "pre-tool-use")]
        event: hook::Event,
        /// Project to brief on. Defaults to OMNIMEM_PROJECT, then the
        /// directory name.
        #[arg(long)]
        project: Option<String>,
        /// The agent calling, which decides how the answer is written.
        #[arg(long, value_enum, default_value = "claude-code")]
        agent: hook::Agent,
    },
    /// Add OmniMem's Claude Code hooks (session-start, the pre-tool-use guard
    /// and session-end) to ~/.claude/settings.json, leaving alone any event
    /// that already has one and everything else in the file. With --db, the
    /// hooks use that database. See docs/claude-code-hook.md.
    InstallHooks {
        /// Write .claude/settings.json in the current folder instead, for
        /// this project only.
        #[arg(long)]
        project: bool,
        /// Show what would be added without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Write OmniMem's OpenCode plugin instead, which runs the same
        /// dead-end guard and session-start briefing from inside OpenCode:
        /// to ~/.config/opencode/plugins, or with --project to
        /// .opencode/plugins here. See guides/opencode.md.
        #[arg(long, conflicts_with_all = ["vibe", "codex", "kiro", "cursor", "hermes"])]
        opencode: bool,
        /// Put OmniMem's hooks in Mistral Vibe's hooks.toml instead: the
        /// dead-end guard and, from Vibe 3.1.1, the session-start briefing,
        /// in ~/.vibe (or $VIBE_HOME), or with --project in .vibe here. See
        /// guides/vibe.md.
        #[arg(long, conflicts_with_all = ["codex", "kiro", "cursor", "hermes"])]
        vibe: bool,
        /// Put OmniMem's hooks in OpenAI Codex's hooks.json instead: the
        /// dead-end guard and the session-start briefing, in ~/.codex (or
        /// $CODEX_HOME), or with --project in .codex here. Codex runs them
        /// once you've trusted them. See guides/codex.md.
        #[arg(long, conflicts_with_all = ["kiro", "cursor", "hermes"])]
        codex: bool,
        /// Put OmniMem's hooks in Kiro instead: the dead-end guard and the
        /// session-start briefing, as ~/.kiro/hooks/omnimem.json, which
        /// Kiro's CLI reads, or with --project as .kiro/hooks/omnimem.json
        /// here, which its IDE reads too. See guides/kiro.md.
        #[arg(long, conflicts_with_all = ["cursor", "hermes"])]
        kiro: bool,
        /// Put OmniMem's hook in Cursor instead: one on `stop`, which hands
        /// a finished session's log to OmniMem for daydream when
        /// DAYDREAM=hooks is set. In ~/.cursor/hooks.json, or with --project
        /// in .cursor/hooks.json here. See guides/cursor.md.
        #[arg(long, conflicts_with = "hermes")]
        cursor: bool,
        /// Put OmniMem's hooks in Hermes Agent instead: the dead-end guard,
        /// the briefing on a session's first turn, and the hand-off of a
        /// finished session to daydream, under `hooks` in ~/.hermes/config.yaml
        /// (or $HERMES_HOME). Hermes asks you to approve each one the first
        /// time it sees it. See guides/hermes.md.
        #[arg(long, conflicts_with = "project")]
        hermes: bool,
    },
    /// Run one RSS ingestion cycle now and print the result. With
    /// --dry-run, fetch and parse the feeds and print what would be
    /// ingested, without summarising or storing anything.
    Rss {
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum ContradictionAction {
    /// Record how a pair was settled. The decision is yours: this is the
    /// command line's equivalent of a click in the settings panel.
    Resolve {
        key_a: String,
        key_b: String,
        /// supersedes, both_valid, both_wrong, false_positive or reopened.
        #[arg(long)]
        outcome: String,
        /// For supersedes: the key of the memory that is current.
        #[arg(long)]
        winner: Option<String>,
        #[arg(long)]
        reason: Option<String>,
        /// Deprioritise the out-of-date memory (both, for both_wrong). Give
        /// it `archive` to archive instead.
        #[arg(
            long,
            value_name = "deprioritise|archive",
            num_args = 0..=1,
            default_missing_value = "deprioritise"
        )]
        retire_loser: Option<String>,
    },
    /// Write a resolution an agent proposed, as it was proposed. With
    /// `--all`, every one waiting, confirmed once by typing how many.
    Accept {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        key_a: Option<String>,
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        key_b: Option<String>,
        /// Accept every proposed resolution: they're listed, then you type
        /// the count once. Telepathy conflicts need a side chosen and are left.
        #[arg(long)]
        all: bool,
    },
    /// Throw a proposed resolution away.
    Discard { key_a: String, key_b: String },
}

fn main() -> Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    attach_parent_console();
    let Cli { db, command } = Cli::parse();
    // The desktop app reads its own settings, keychain and all, and
    // install-hooks needs none; every other command reads the settings file
    // of the install it works on, before anything reads a setting.
    #[cfg(feature = "desktop")]
    let runs_desktop = matches!(command, None | Some(Command::Desktop { .. }));
    #[cfg(not(feature = "desktop"))]
    let runs_desktop = command.is_none();
    let settings = if runs_desktop || matches!(command, Some(Command::InstallHooks { .. })) {
        SettingsFile::None
    } else {
        load_settings_file()?
    };
    let default_level = if matches!(
        command,
        Some(
            Command::Import { .. }
                | Command::Export { .. }
                | Command::Audit { .. }
                | Command::Contradictions { .. }
                | Command::Trust { .. }
                | Command::Logs { .. }
                | Command::Stats
                | Command::Healthcheck
                | Command::Search { .. }
                | Command::Embed { .. }
                | Command::Cloud { .. }
                | Command::Telepathy { .. }
                | Command::AdminLink
                | Command::Hook { .. }
                | Command::InstallHooks { .. }
                // The client that started it shows what it says on stderr,
                // often as an error: say only what is one.
                | Command::Stdio
        )
    ) {
        "warn"
    } else {
        "info"
    };
    let filter = omnimem_core::env::var("OMNIMEM_LOG")
        .and_then(|level| tracing_subscriber::EnvFilter::try_new(level).ok())
        .unwrap_or_else(|| tracing_subscriber::EnvFilter::new(default_level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    if let SettingsFile::Unreadable(path, error) = &settings {
        tracing::warn!(
            "can't read {} ({error}), so its settings don't apply to this command. \
             Run it as a user that can, such as the service's: sudo -u omnimem omnimem ...",
            path.display()
        );
    }

    let Some(command) = command else {
        return run_default(db);
    };
    #[cfg(feature = "desktop")]
    if let Command::Desktop { smoke_test } = command {
        return desktop(db, smoke_test);
    }
    if let Command::InstallHooks {
        project,
        dry_run,
        opencode,
        vibe,
        codex,
        kiro,
        cursor,
        hermes,
    } = command
    {
        let target = if opencode {
            install_hooks::Target::OpenCode
        } else if vibe {
            install_hooks::Target::Vibe
        } else if codex {
            install_hooks::Target::Codex
        } else if kiro {
            install_hooks::Target::Kiro
        } else if cursor {
            install_hooks::Target::Cursor
        } else if hermes {
            install_hooks::Target::Hermes
        } else {
            install_hooks::Target::ClaudeCode
        };
        return install_hooks::run(db.as_deref(), project, dry_run, target);
    }
    if let Command::Healthcheck = command {
        return healthcheck::run();
    }
    // A scan opens no database, so it doesn't look for one either.
    if let Command::Logs {
        action: logs_cli::LogsCommand::Scan { path, client, json },
    } = &command
    {
        return logs_cli::scan(path, client.as_deref(), *json);
    }
    let db = resolve_db(db, &settings)?;
    // What a command writes is the command line's, unless it says otherwise.
    let _audit = omnimem_store::enter(omnimem_store::Actor::Cli, "");
    match command {
        Command::Serve => serve(&db.path, &settings),
        Command::Stdio => omnimem_app::run_stdio(&db.path, CancellationToken::new()),
        Command::AdminLink => {
            db.must_exist(Some("start the server once first"))?;
            admin_link(&db.path)
        }
        Command::Import {
            file,
            no_embed,
            create,
        } => {
            if !create {
                db.must_exist(Some("pass --create to start a new one there"))?;
            }
            import(&db, &file, no_embed)
        }
        Command::Export { file, feeds, audit } => {
            db.must_exist(None)?;
            export(&db, &file, feeds, audit)
        }
        Command::Audit {
            key,
            since,
            actor,
            action,
            limit,
            json,
        } => {
            db.must_exist(None)?;
            audit_log(&db.path, key, since, actor, action, limit, json)
        }
        Command::Contradictions { action, json } => {
            db.must_exist(None)?;
            contradictions(&db.path, action, json)
        }
        Command::Trust { action } => {
            db.must_exist(None)?;
            trust_cli::run(&db.path, action)
        }
        Command::Logs {
            action: logs_cli::LogsCommand::Daydream { no_import, json },
        } => {
            db.must_exist(Some("start OmniMem once first"))?;
            logs_cli::daydream(&open_engine(&db.path)?, no_import, json)
        }
        // Where the logs are needs no database: before OmniMem has run
        // here, it says what is there to read.
        Command::Logs {
            action: logs_cli::LogsCommand::Sources { json },
        } if !db.path.exists() => logs_cli::sources_without_a_store(json),
        Command::Logs { action } => {
            db.must_exist(Some("start OmniMem once first"))?;
            logs_cli::run(&db.path, action)
        }
        Command::Hook {
            event,
            project,
            agent,
        } => {
            // A hook never fails the tool call or session it answers: say why
            // in the hook log and let the work carry on.
            if let Err(error) = db.must_exist(None) {
                eprintln!("omnimem hook: {error:#}");
                return Ok(());
            }
            hook::run(&db.path, event, project.as_deref(), agent)
        }
        Command::Stats => {
            db.must_exist(None)?;
            stats(&db.path)
        }
        Command::Search {
            query,
            namespace,
            top_k,
            project,
            all_states,
            valid_at,
            known_at,
            json,
        } => {
            db.must_exist(None)?;
            let as_of = omnimem_engine::AsOf::parse(valid_at.as_deref(), known_at.as_deref())
                .map_err(|e| anyhow!("{e}"))?;
            search(
                &db.path, &query, &namespace, top_k, project, all_states, as_of, json,
            )
        }
        Command::Embed { text } => embed(&text),
        Command::Cloud { action } => {
            // Only what works on the store needs it: opening a backup, setting
            // up a key, enrolling and listing work on a machine that has none,
            // as recovering onto a new one does.
            if matches!(
                action,
                CloudAction::Report
                    | CloudAction::Backup {
                        action: BackupAction::Now | BackupAction::Restore { .. }
                    }
            ) {
                db.must_exist(Some("start OmniMem once first"))?;
            }
            cloud(&db.path, action, &settings)
        }
        Command::Telepathy { action } => {
            db.must_exist(Some("start OmniMem once first"))?;
            telepathy(&db.path, action)
        }
        Command::InstallHooks { .. } | Command::Healthcheck => unreachable!("handled above"),
        Command::Rss { dry_run } => {
            db.must_exist(None)?;
            rss(&db.path, dry_run)
        }
        #[cfg(feature = "desktop")]
        Command::Desktop { .. } => unreachable!("handled above"),
    }
}

/// The server package's settings file and database. The service is pointed
/// at the settings file explicitly; other commands look for it, so that run
/// on a server they work on the server's store with the server's settings.
#[cfg(target_os = "linux")]
const SERVER_SETTINGS: &str = "/etc/omnimem/omnimem.env";
#[cfg(target_os = "linux")]
const SERVER_DATA: &str = "/var/lib/omnimem";

/// What `load_settings_file` found.
enum SettingsFile {
    None,
    Loaded(PathBuf),
    /// There, but not readable by whoever ran the command.
    Unreadable(PathBuf, std::io::Error),
}

/// Install the settings file as the overlay `omnimem_core::env` reads: the
/// file `OMNIMEM_ENV_FILE` names, else the server package's, else the desktop
/// app's `omnimem.env`. An environment variable still wins over the file.
///
/// The server reads its file this way rather than through systemd's
/// `EnvironmentFile`, which would hand it `8765 # the default` for a line
/// with a trailing comment.
fn load_settings_file() -> Result<SettingsFile> {
    if let Some(path) = std::env::var_os("OMNIMEM_ENV_FILE").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        // Named explicitly, as the service does: a file that can't be read
        // is an error, not something to start without.
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading OMNIMEM_ENV_FILE ({})", path.display()))?;
        install_overlay(parse_settings(&text));
        return Ok(SettingsFile::Loaded(path));
    }
    let mut candidates = Vec::new();
    #[cfg(target_os = "linux")]
    candidates.push(PathBuf::from(SERVER_SETTINGS));
    if let Ok(dir) = omnimem_app::default_data_dir() {
        candidates.push(dir.join("omnimem.env"));
    }
    for path in candidates {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                install_overlay(parse_settings(&text));
                return Ok(SettingsFile::Loaded(path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Ok(SettingsFile::Unreadable(path, e)),
        }
    }
    Ok(SettingsFile::None)
}

/// The database a command works on, and how it was chosen, for messages.
struct Database {
    path: PathBuf,
    chosen_by: String,
}

/// `--db` or `OMNIMEM_DB`, then `OMNIMEM_DB` from the settings file, then the
/// server package's database where that is installed, then the desktop app's.
/// Never a path relative to wherever the command happens to run.
fn resolve_db(flag: Option<PathBuf>, settings: &SettingsFile) -> Result<Database> {
    if let Some(path) = flag.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(Database {
            path,
            chosen_by: "--db or OMNIMEM_DB".into(),
        });
    }
    if let Some(path) = omnimem_core::env::var("OMNIMEM_DB").filter(|p| !p.trim().is_empty()) {
        let file = match settings {
            SettingsFile::Loaded(file) => file.display().to_string(),
            _ => "the settings file".into(),
        };
        return Ok(Database {
            path: PathBuf::from(path.trim()),
            chosen_by: format!("OMNIMEM_DB in {file}"),
        });
    }
    #[cfg(target_os = "linux")]
    if Path::new(SERVER_DATA).is_dir() {
        return Ok(Database {
            path: Path::new(SERVER_DATA).join("omnimem.db"),
            chosen_by: "the server package's default".into(),
        });
    }
    Ok(Database {
        path: omnimem_app::default_data_dir()?.join("omnimem.db"),
        chosen_by: "the desktop app's data folder".into(),
    })
}

impl Database {
    /// Commands that work on an existing store refuse to start a new, empty
    /// one somewhere unexpected; `create_hint` says how to ask for one.
    fn must_exist(&self, create_hint: Option<&str>) -> Result<()> {
        let path = self.path.display();
        let chosen_by = &self.chosen_by;
        match self.path.try_exists() {
            Ok(true) => Ok(()),
            Ok(false) => {
                let create = create_hint
                    .map(|hint| format!(", or {hint}"))
                    .unwrap_or_default();
                bail!(
                    "there's no OmniMem database at {path} (from {chosen_by}). \
                     Point at yours with --db <file> or OMNIMEM_DB{create}"
                )
            }
            Err(e) => bail!(
                "can't reach the database at {path} (from {chosen_by}): {e}. \
                 Run this as a user that can, such as the service's: sudo -u omnimem omnimem ..."
            ),
        }
    }
}

/// A windowed build has no console of its own: when it was started from a
/// terminal, print to the terminal's. Started from the Start menu there is
/// no parent console, and this quietly does nothing.
#[cfg(all(windows, feature = "desktop"))]
fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: no pointers; it only fails when there is no console to attach to.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// No command: the desktop app when it is built in, otherwise the help.
#[cfg(feature = "desktop")]
fn run_default(db: Option<PathBuf>) -> Result<()> {
    desktop(db, false)
}

#[cfg(not(feature = "desktop"))]
fn run_default(_db: Option<PathBuf>) -> Result<()> {
    use clap::CommandFactory;
    Cli::command().print_help()?;
    std::process::exit(2);
}

#[cfg(feature = "desktop")]
fn desktop(db: Option<PathBuf>, smoke_test: bool) -> Result<()> {
    let db = match db {
        Some(db) => db,
        None => omnimem_app::default_data_dir()?.join("omnimem.db"),
    };
    omnimem_desktop::run(omnimem_desktop::DesktopOptions {
        data_dir: data_dir(&db),
        db,
        smoke_test,
    })
}

/// The MCP server, with the settings panel at `/admin`. Its Configuration
/// page edits the settings file this run loaded, secrets and all, since a
/// server has no keychain.
fn serve(db: &Path, settings: &SettingsFile) -> Result<()> {
    let panel = Panel::new();
    panel.set_feeds_path(feeds_path(db));
    if let SettingsFile::Loaded(path) = settings {
        panel.set_settings_path(path.clone());
        panel.set_secret_store(Arc::new(SettingsFileSecrets::new(path.clone())));
    }
    let overhead = omnimem_app::context_overhead();
    panel.set_static_overhead(StaticOverhead {
        instructions_chars: overhead.instructions_chars,
        tool_count: overhead.tool_count,
        tool_schemas_chars: overhead.tool_schemas_chars,
        deferred_names_chars: overhead.deferred_names_chars,
    });
    run_services(
        db,
        CancellationToken::new(),
        true,
        Some(panel),
        None,
        &|_| {},
    )
}

/// Mint a sign-in code in the store the server reads and print the link.
fn admin_link(db: &Path) -> Result<()> {
    if !omnimem_settings::admin_panel_enabled() {
        bail!("the settings panel is off here (ADMIN_PANEL=false)");
    }
    let store = Store::open(db).with_context(|| format!("opening {}", db.display()))?;
    let code = mint_sign_in_code(&store, PRINTED_CODE_LIFETIME).map_err(|e| anyhow!(e))?;
    println!("{}", sign_in_url(&server_address(), &code));
    eprintln!(
        "Open it within {} minutes; it works once.",
        PRINTED_CODE_LIFETIME.as_secs() / 60
    );
    Ok(())
}

/// Where a browser reaches this server: the first address `MCP_PUBLIC_URL`
/// or `OAUTH_BASE_URL` lists, the name it fetches its certificate for, or
/// this machine's port.
fn server_address() -> String {
    let var = |name: &str| omnimem_core::env::var(name);
    address_from(
        [var("MCP_PUBLIC_URL"), var("OAUTH_BASE_URL")],
        var(omnimem_core::env::ACME_DOMAIN),
        var("MCP_PORT"),
        omnimem_core::env::serves_tls(),
    )
}

fn address_from(
    public: [Option<String>; 2],
    acme: Option<String>,
    port: Option<String>,
    tls: bool,
) -> String {
    let listed = public
        .iter()
        .flatten()
        .flat_map(|urls| urls.split(','))
        .map(str::trim)
        .find(|url| url.starts_with("http://") || url.starts_with("https://"));
    if let Some(url) = listed {
        return url.to_owned();
    }
    // The certificate authority reached this server on port 443 of the
    // name, whatever port it listens on behind a forward, so a browser can.
    let name = acme.as_deref().and_then(|names| {
        names
            .split(',')
            .map(str::trim)
            .find(|name| !name.is_empty())
    });
    if let Some(name) = name {
        return format!("https://{}", name.to_ascii_lowercase());
    }
    let port = port
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(8765);
    let scheme = if tls { "https" } else { "http" };
    format!("{scheme}://127.0.0.1:{port}")
}

fn cloud(db: &Path, action: CloudAction, settings: &SettingsFile) -> Result<()> {
    use omnimem_app::cloud;
    let data = data_dir(db);
    not_as_root_over(&data)?;
    match action {
        CloudAction::Enrol { code, label } => {
            let enrolled = cloud::enrol(&data, &code, label.as_deref())?;
            println!(
                "Enrolled with {} as {}.",
                enrolled.url, enrolled.instance_id
            );
            println!("A running OmniMem starts reporting within a minute, then once an hour.");
            println!("To see exactly what it sends: omnimem cloud report");
            if let Some(name) = &enrolled.name {
                println!();
                println!("Its name is {name}, which points here after the first report.");
                println!("To serve HTTPS at that name: sudo omnimem-https {name}");
            } else {
                println!();
                println!(
                    "It has no name under omnimem.cloud: those go to instances launched from OmniMem on AWS Marketplace."
                );
            }
        }
        CloudAction::Status => match cloud::enrolment(&data)? {
            Some(enrolled) => {
                println!(
                    "Enrolled with {} as {}.",
                    enrolled.url, enrolled.instance_id
                );
                println!("Its key is in {}.", cloud::enrolment_path(&data).display());
                if let Some(name) = &enrolled.name {
                    println!("Its name is {name}.");
                }
                match omnimem_app::cloud_tunnel::in_force(&data) {
                    Some((tunnel, _)) => {
                        println!(
                            "It has given this instance a tunnel: {}/mcp",
                            tunnel.public_url
                        );
                    }
                    _ if !omnimem_app::cloud_tunnel::enabled() => {
                        println!("Tunnels from the dashboard are off (CLOUD_TUNNEL=false).");
                    }
                    _ => println!("No tunnel is switched on for it in the dashboard."),
                }
            }
            None => println!("Not enrolled. Nothing is sent to OmniMem Cloud."),
        },
        CloudAction::Report => {
            let report = cloud::report_preview(db)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if cloud::enrolment(&data)?.is_none() {
                eprintln!("Not enrolled, so this is sent nowhere.");
            }
        }
        CloudAction::Leave => {
            let left = cloud::leave(&data)?;
            println!(
                "Left {}. It has forgotten {}, and the key is deleted.",
                left.url, left.instance_id
            );
            if omnimem_app::cloud_backup::key(&data)?.is_some() {
                println!(
                    "Backups it already holds stay for the rest of their two months, and open with your recovery code."
                );
            }
        }
        CloudAction::Backup { action } => cloud_backup(&data, action, settings)?,
    }
    Ok(())
}

/// The conflicts telepathy left for a person, as `telepathy status` lists
/// them: each side numbered, with the machine that said it.
fn print_conflicts(store: &omnimem_store::Store, me: &str) -> Result<()> {
    let conflicts = store.telepathy_conflicts()?;
    if conflicts.is_empty() {
        println!("No conflicts waiting.");
        return Ok(());
    }
    let labels = store.telepathy_labels()?;
    println!(
        "Conflicts waiting for you: {}. Settle one in the settings panel, or with `omnimem telepathy settle <kind> <key> <side>`.",
        conflicts.len()
    );
    for conflict in &conflicts {
        match &conflict.other {
            Some(other) => println!(
                "  {} {} --other {other}",
                conflict.kind.as_str(),
                conflict.key
            ),
            None => println!("  {} {}", conflict.kind.as_str(), conflict.key),
        }
        for (n, side) in conflict.sides.iter().enumerate() {
            let who = if side.machine == me {
                "this machine".to_owned()
            } else if side.machine.is_empty() {
                "a machine, before telepathy".to_owned()
            } else {
                labels
                    .get(&side.machine)
                    .cloned()
                    .unwrap_or_else(|| side.machine.clone())
            };
            let said = match conflict.kind {
                omnimem_store::ConflictKind::Trust => {
                    side.value["trust"].as_str().unwrap_or_default().to_owned()
                }
                omnimem_store::ConflictKind::Skill => format!(
                    "a body of {} lines",
                    side.value["body"]
                        .as_str()
                        .unwrap_or_default()
                        .lines()
                        .count()
                ),
                omnimem_store::ConflictKind::Resolution => {
                    let winner = side.value["winner"]
                        .as_str()
                        .map_or(String::new(), |w| format!(", {w} is current"));
                    format!(
                        "{}{winner}",
                        side.value["outcome"].as_str().unwrap_or_default()
                    )
                }
            };
            println!("    {n}: {who}: {said}");
        }
    }
    Ok(())
}

fn telepathy(db: &Path, action: TelepathyAction) -> Result<()> {
    use omnimem_app::cloud_telepathy as telepathy;
    let data = data_dir(db);
    not_as_root_over(&data)?;
    let store =
        omnimem_store::Store::open_lazy(db).with_context(|| format!("opening {}", db.display()))?;
    match action {
        TelepathyAction::Join { code_stdin, pair } => {
            if let Some(already) = telepathy::joined(&data)? {
                bail!(
                    "this machine joined telepathy on {}: `omnimem telepathy status` says how it stands",
                    utc(already.joined_at)
                );
            }
            let code = recovery_code(None, code_stdin)?;
            if let Some(pair) = pair {
                let given = pair_as_joiner(&data, &pair)?;
                println!(
                    "{}",
                    match given {
                        telepathy::Gift::BackupKey(_) =>
                            "The other machine sent its backup key: this one's backups open with the same recovery code.",
                        telepathy::Gift::SyncKey(_) =>
                            "The other machine sent the sync key only: this machine syncs, and opens no backup.",
                    }
                );
            }
            let had_key = telepathy::sync_key(&data)?.is_some();
            let (joined, seeded) = telepathy::join(&data, &store, code.as_deref(), |key| {
                check_group_model(&data, key)
            })?;
            println!("Joined telepathy as {}.", joined.instance_id);
            if !had_key && code.is_none() {
                print_code(&omnimem_app::cloud_backup::key(&data)?.expect("join made one"));
                println!();
                println!("Join your other machines with this same code:");
                println!("  omnimem telepathy join --code-stdin");
            }
            println!("{seeded} memories and suppressed topics are queued for your other machines.");
            println!(
                "A running OmniMem starts within a minute, once telepathy is switched on for this machine's group in the OmniMem Cloud dashboard."
            );
        }
        TelepathyAction::Status => {
            let Some(joined) = telepathy::joined(&data)? else {
                println!("Not joined. Nothing is recorded or sent for telepathy.");
                return Ok(());
            };
            println!(
                "Joined as {} on {}, with key {}.",
                joined.instance_id,
                utc(joined.joined_at),
                joined.key_id
            );
            if let Some(state) = store.telepathy_state()? {
                println!(
                    "Waiting to go: {}. Batches applied from other machines: {}.",
                    state.outbox, state.applied
                );
            }
            let position = telepathy::position(&store);
            let known = telepathy::status(&store);
            if let Some(status) = &known {
                match (&status.group_id, status.on) {
                    (Some(group), true) => println!("Group {group}: telepathy is on."),
                    (Some(group), false) => println!(
                        "Group {group}: telepathy is off there. Switch it on in the OmniMem Cloud dashboard."
                    ),
                    (None, _) => println!(
                        "This machine is in no group yet. Put it in one in the OmniMem Cloud dashboard."
                    ),
                }
                println!(
                    "The group's log reaches {}; this machine has read to {}. Last heard {}.",
                    status.head,
                    position.after,
                    utc(status.at)
                );
                match status.snapshot {
                    Some(seq) => println!(
                        "The latest snapshot covers the log to {seq}, and the relay keeps what comes after it."
                    ),
                    None => println!("No snapshot has been taken yet."),
                }
                for machine in &status.machines {
                    let when = |t: Option<u64>| t.map_or_else(|| "never".to_owned(), utc);
                    println!(
                        "  {}{}: last sent {}, last read {}",
                        machine.label.as_deref().unwrap_or(&machine.instance_id),
                        if machine.instance_id == joined.instance_id {
                            " (this one)"
                        } else {
                            ""
                        },
                        when(machine.pushed_at),
                        when(machine.pulled_at)
                    );
                }
                if let Some(why) = &status.stopped {
                    println!("Stopped: {why}.");
                }
                // The reading list is the group's, and one machine fetches it.
                let fetching = telepathy::feeds::fetching(&store);
                if fetching.nobody() {
                    println!("Feeds: {}.", fetching.words());
                } else if fetching.feeds > 0 || fetching.here {
                    println!("Feeds: {}", fetching.words());
                }
            } else {
                println!(
                    "OmniMem hasn't heard from OmniMem Cloud about telepathy yet: is it running?"
                );
            }
            print_conflicts(&store, &joined.instance_id)?;
        }
        TelepathyAction::Sync => {
            // Asked of the running OmniMem, never done here: one process
            // does this machine's syncing, and this one has no embedder.
            let done = telepathy::request_sync(&data, &store)?;
            if done.problem.is_some() {
                bail!("{}", done.words());
            }
            println!("{}", done.words());
            let position = telepathy::position(&store);
            let outbox = store.telepathy_state()?.map_or(0, |state| state.outbox);
            match telepathy::status(&store) {
                Some(status) => println!(
                    "This machine has read to {} of {}. Waiting to go: {outbox}.",
                    position.after, status.head
                ),
                None => println!("Waiting to go: {outbox}."),
            }
        }
        TelepathyAction::Settle {
            kind,
            key,
            side,
            other,
            reason,
        } => {
            if kind == "skill" {
                bail!(
                    "choose a skill's body in the settings panel's Skills page, which shows both"
                );
            }
            drop(store);
            let engine = hook::open_engine_without_embedder(db)?;
            engine
                .settle_conflict(
                    &kind,
                    &key,
                    other.as_deref(),
                    side,
                    reason.as_deref(),
                    "cli",
                )
                .map_err(|e| anyhow!("{e}"))?;
            println!("Settled. Your other machines take it as they next sync.");
        }
        TelepathyAction::SettleTrust { keep, reason } => {
            drop(store);
            let engine = hook::open_engine_without_embedder(db)?;
            let conflicts = engine.telepathy_conflicts().map_err(|e| anyhow!("{e}"))?;
            // A machine by the name it was paired under too, which this
            // one's own sides are listed as "this machine" rather than.
            let named: Vec<String> = engine
                .store()
                .telepathy_labels()?
                .into_iter()
                .filter(|(_, name)| *name == keep)
                .map(|(id, _)| id)
                .collect();
            // The ones `keep` has a side in, which is what would be settled.
            let mut shown = Vec::new();
            let mut changes = std::collections::BTreeMap::<String, usize>::new();
            for c in conflicts.iter().filter(|c| c["kind"] == "trust") {
                let sides = c["sides"].as_array().cloned().unwrap_or_default();
                let Some(kept) = sides.iter().find(|s| {
                    let id = s["machine"].as_str().unwrap_or("");
                    id == keep || s["label"] == keep.as_str() || named.iter().any(|n| n == id)
                }) else {
                    continue;
                };
                let others: Vec<String> = sides
                    .iter()
                    .filter(|s| *s != kept)
                    .map(|s| s["trust"].as_str().unwrap_or("").to_owned())
                    .collect();
                *changes
                    .entry(format!(
                        "{} over {}",
                        kept["trust"].as_str().unwrap_or(""),
                        others.join(", ")
                    ))
                    .or_default() += 1;
                shown.push(c["key"].as_str().unwrap_or("").to_owned());
            }
            if shown.is_empty() {
                println!(
                    "No trust conflict has a side from {keep}. `omnimem telepathy status` names the machines."
                );
                return Ok(());
            }
            for (change, n) in &changes {
                println!("{n:>6}  {change}");
            }
            in_person::confirm_batch(
                &format!("keep {keep}'s trust on these {} memories", shown.len()),
                shown.len(),
            )?;
            let done = engine
                .settle_trust_conflicts(&keep, &shown, reason.as_deref())
                .map_err(|e| anyhow!("{e}"))?;
            println!(
                "Settled {}. Your other machines take it as they next sync.",
                done.settled
            );
            if done.gone > 0 {
                println!("{} were no longer in conflict.", done.gone);
            }
            if done.no_side > 0 {
                println!(
                    "{} were left: {keep} had no side in them by then.",
                    done.no_side
                );
            }
        }
        TelepathyAction::Pair { sync_key_only } => pair_as_holder(&data, sync_key_only)?,
        TelepathyAction::Leave => {
            if telepathy::leave(&data, &store)? {
                println!(
                    "Left telepathy. Nothing more is recorded or sent, and every memory here stays."
                );
            } else {
                println!("This machine hadn't joined telepathy.");
            }
        }
    }
    Ok(())
}

/// What `omnimem telepathy join` checks before it writes anything (see
/// `cloud_telepathy::check_group_model`), saying when it couldn't.
fn check_group_model(data: &Path, key: &omnimem_app::cloud_telepathy::SyncKey) -> Result<()> {
    if let Some(note) = omnimem_app::cloud_telepathy::check_group_model(data, key)? {
        eprintln!("{note}");
    }
    Ok(())
}

/// The group this machine is in, as OmniMem Cloud says, for pairing.
fn group_for_pairing(relay: &omnimem_app::cloud_telepathy::CloudRelay) -> Result<String> {
    omnimem_app::cloud_telepathy::group_of(relay)
}

fn enrolled_relay(data: &Path) -> Result<omnimem_app::cloud_telepathy::CloudRelay> {
    let enrolment = omnimem_app::cloud::enrolment(data)?.ok_or_else(|| {
        anyhow::anyhow!(
            "this instance isn't enrolled with OmniMem Cloud: `omnimem cloud enrol` first"
        )
    })?;
    Ok(omnimem_app::cloud_telepathy::CloudRelay { enrolment })
}

/// How often each side of a pairing looks at the mailbox.
const PAIR_LOOK: std::time::Duration = std::time::Duration::from_secs(2);

/// `omnimem telepathy pair`: open a pairing, show its code, and hand the key
/// to the machine that answers with it.
fn pair_as_holder(data: &Path, sync_only: bool) -> Result<()> {
    use omnimem_app::cloud_telepathy as telepathy;
    let relay = enrolled_relay(data)?;
    let gift = telepathy::gift(data, sync_only)?;
    let group = group_for_pairing(&relay)?;
    let mut holder = telepathy::Holder::open(&relay, &group, &relay.enrolment.instance_id, gift)?;
    println!("On the other machine, run:");
    println!();
    println!("  omnimem telepathy join --pair {}", holder.code);
    println!();
    println!(
        "The code works once, for ten minutes (until {}). Waiting for the other machine…",
        utc(holder.expires_at)
    );
    loop {
        if omnimem_app::cloud::now() >= holder.expires_at {
            bail!(
                "ten minutes went by without the other machine: run `omnimem telepathy pair` again"
            );
        }
        std::thread::sleep(PAIR_LOOK);
        match holder.step(&relay)? {
            telepathy::Held::Waiting => {}
            telepathy::Held::Wrong { joiner } => {
                eprintln!("{joiner} tried a wrong code. The pairing stays open for another try.");
            }
            telepathy::Held::Closed => {
                bail!(
                    "three wrong codes were tried, so the pairing is closed: run `omnimem telepathy pair` again"
                );
            }
            telepathy::Held::Sent { joiner } => {
                println!("Sent the key to {joiner}, sealed. It joins as soon as it has opened it.");
                return Ok(());
            }
        }
    }
}

/// `omnimem telepathy join --pair <code>`: answer the pairing the code names
/// and keep the key the other machine sends.
fn pair_as_joiner(data: &Path, code: &str) -> Result<omnimem_app::cloud_telepathy::Gift> {
    use omnimem_app::cloud_telepathy as telepathy;
    let code = telepathy::Code::parse(code)?;
    let relay = enrolled_relay(data)?;
    let group = group_for_pairing(&relay)?;
    let joiner = telepathy::Joiner::answer(&relay, &group, &relay.enrolment.instance_id, &code)?;
    println!(
        "Answered pairing {}. Waiting for the other machine to send the key…",
        code.slot
    );
    let until = omnimem_app::cloud::now() + 10 * 60;
    loop {
        if omnimem_app::cloud::now() >= until {
            bail!("the other machine didn't send the key within ten minutes: pair again");
        }
        std::thread::sleep(PAIR_LOOK);
        match joiner.step(&relay)? {
            telepathy::Paired::Waiting => {}
            telepathy::Paired::Refused { tries_left } => bail!(
                "the other machine says that code is wrong ({tries_left} tries left on it): check it and run this again"
            ),
            telepathy::Paired::Closed => bail!(
                "that pairing had three wrong codes and is closed: run `omnimem telepathy pair` on the other machine again"
            ),
            telepathy::Paired::Got(gift) => {
                telepathy::keep_gift(data, &gift)?;
                return Ok(gift);
            }
        }
    }
}

/// A time as a person reads it, in UTC, which is what the dashboard sets.
fn utc(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map_or_else(
            || seconds.to_string(),
            |t| t.format("%Y-%m-%d %H:%M UTC").to_string(),
        )
}

fn print_code(key: &omnimem_app::cloud_backup::BackupKey) {
    println!();
    println!("    {}", key.code());
    println!();
    println!("This is the recovery code for this instance's backups. Keep it somewhere");
    println!("that isn't this machine: a password manager, or paper.");
    println!();
    println!("Every backup is sealed with it before it leaves here, and OmniMem Cloud");
    println!("never sees it. If this machine is lost and you don't have the code, the");
    println!("backups can't be opened by you, by us or by anyone. There is no reset.");
}

/// Root, working on a data folder that belongs to someone else (the
/// service's user), would leave files there the service can't read: a
/// request it never sees, a key it can't open. Said before anything is
/// written, with the command that works.
fn not_as_root_over(data: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(me) = std::fs::metadata("/proc/self") else {
            return Ok(());
        };
        let Ok(folder) = std::fs::metadata(data) else {
            return Ok(());
        };
        if me.uid() == 0 && folder.uid() != 0 {
            let user = user_name(folder.uid()).unwrap_or_else(|| folder.uid().to_string());
            let args: Vec<String> = std::env::args().skip(1).collect();
            bail!(
                "{} belongs to {user}, who OmniMem runs as, and files made here as root would be ones it can't read. Run it as that user:\n  sudo -u {user} omnimem {}",
                data.display(),
                args.join(" ")
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = data;
    Ok(())
}

#[cfg(target_os = "linux")]
fn user_name(uid: u32) -> Option<String> {
    std::fs::read_to_string("/etc/passwd")
        .ok()?
        .lines()
        .find_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let id: u32 = fields.nth(1)?.parse().ok()?;
            (id == uid).then(|| name.to_owned())
        })
}

/// A recovery code from `--code`, or from standard input with `--code-stdin`.
fn recovery_code(code: Option<String>, from_stdin: bool) -> Result<Option<String>> {
    use std::io::IsTerminal;
    if !from_stdin {
        return Ok(code);
    }
    if std::io::stdin().is_terminal() {
        eprint!("Recovery code: ");
    }
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading the recovery code")?;
    let line = line.trim();
    if line.is_empty() {
        bail!("no recovery code on standard input");
    }
    Ok(Some(line.to_owned()))
}

/// Refuse to replace a file that is there, unless told to.
fn not_there(path: &Path, force: bool) -> Result<()> {
    if !force && path.exists() {
        bail!(
            "{} is already there: pass --force to replace it",
            path.display()
        );
    }
    Ok(())
}

/// A new file only its owner can read: what an opened backup is written to.
fn private_file(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| file.write_all(contents))
        .with_context(|| format!("writing {}", path.display()))
}

/// Put a backup's settings into this machine's settings file. Says which
/// were set, by name: a value is never printed.
fn apply_settings(
    settings: &std::collections::BTreeMap<String, String>,
    file: &SettingsFile,
    data: &Path,
) -> Result<()> {
    let path = match file {
        SettingsFile::Loaded(path) | SettingsFile::Unreadable(path, _) => path.clone(),
        SettingsFile::None => data.join("omnimem.env"),
    };
    // The desktop app keeps secrets in the keychain, which this command
    // doesn't reach: they are never written into its settings file instead.
    let desktop = omnimem_app::default_data_dir().is_ok_and(|dir| path == dir.join("omnimem.env"));
    let secrets = omnimem_settings::secret_settings();
    let mut changed = Vec::new();
    let mut skipped = Vec::new();
    for (name, value) in settings {
        if desktop && secrets.contains(&name.as_str()) {
            skipped.push(name.as_str());
            continue;
        }
        if omnimem_settings::set_file_setting(&path, name, value).map_err(|e| anyhow!(e))? {
            changed.push(name.as_str());
        }
    }
    if !skipped.is_empty() {
        println!(
            "Not put back: {}. The desktop app keeps secrets in the keychain, not in {}: set them on the panel's Configuration page, or restore from its Backups page, which puts them in the keychain.",
            skipped.join(", "),
            path.display()
        );
    }
    if changed.is_empty() {
        println!(
            "The backup's {} settings are already what {} has.",
            settings.len(),
            path.display()
        );
    } else {
        println!("Set in {}: {}.", path.display(), changed.join(", "));
        println!("They take effect when OmniMem is next started.");
    }
    println!(
        "Left alone, since they describe the machine and not the service: where the database is, the address and port, and certificate files."
    );
    Ok(())
}

fn cloud_backup(data: &Path, action: BackupAction, settings_file: &SettingsFile) -> Result<()> {
    use omnimem_app::{cloud, cloud_backup as backup};
    let need_key = || {
        backup::key(data)?.ok_or_else(|| {
            anyhow!("this instance has no backup key: `omnimem cloud backup setup --code` takes one from your recovery code")
        })
    };
    let enrolled = || {
        cloud::enrolment(data)?.ok_or_else(|| {
            anyhow!("this instance isn't enrolled with OmniMem Cloud: `omnimem cloud enrol` first")
        })
    };
    match action {
        BackupAction::Setup { code, code_stdin } => {
            let code = recovery_code(code, code_stdin)?;
            let had = backup::key(data)?.is_some();
            let key = backup::setup(data, code.as_deref())?;
            match (had, code.is_some()) {
                (true, _) => println!("This instance already has its backup key."),
                (false, true) => println!("Took the backup key from your recovery code."),
                (false, false) => println!("Made this instance's backup key."),
            }
            print_code(&key);
            println!();
            println!("A running OmniMem tells OmniMem Cloud the key is ready within a few");
            println!("minutes, and the first backup follows once backups are paid for.");
        }
        BackupAction::Code => match backup::key(data)? {
            Some(key) => print_code(&key),
            None => {
                bail!("this instance has no backup key yet: `omnimem cloud backup setup` makes one")
            }
        },
        BackupAction::ForgetKey => {
            if backup::forget_key(data)? {
                println!(
                    "Deleted this instance's backup key. Its backups open only with the recovery code now."
                );
            } else {
                println!("This instance has no backup key.");
            }
        }
        BackupAction::List => {
            let enrolment = enrolled()?;
            let mine = backup::key(data)?.map(|key| key.id());
            let stored = backup::list(&enrolment)?;
            if stored.is_empty() {
                println!("OmniMem Cloud holds no backups for your account.");
            }
            for one in stored {
                let from = if one.instance_id == enrolment.instance_id {
                    "this instance".to_owned()
                } else {
                    one.label.clone().unwrap_or_else(|| one.instance_id.clone())
                };
                let opens = match &mine {
                    Some(id) if *id == one.key_id => "",
                    Some(_) => "  (sealed with another recovery code)",
                    None => "  (no backup key here yet)",
                };
                println!(
                    "{}  {}  {:>8.1} MB  {} records  from {from}, kept until {}{opens}",
                    one.id,
                    utc(one.created_at),
                    one.size as f64 / (1024.0 * 1024.0),
                    one.memories.map_or_else(|| "?".into(), |n| n.to_string()),
                    utc(one.expires_at),
                );
            }
        }
        BackupAction::Delete { backup: id } => {
            backup::delete(&enrolled()?, &id)?;
            println!("Deleted {id} from OmniMem Cloud. It can't be brought back.");
        }
        BackupAction::Now => {
            enrolled()?;
            let outcome = backup::request(data, "backup", None, |line| println!("{line}"))?;
            if !outcome.ok {
                bail!("{}", outcome.message);
            }
            println!("{}", outcome.message);
        }
        BackupAction::Restore {
            backup: id,
            file,
            settings,
        } => {
            let key = need_key()?;
            // Opened here first when its settings are wanted, so a file or
            // a code that is wrong is found before anything is restored. A
            // file is handed to the service as a copy in the data folder,
            // which it can read whatever its sandbox; a backup fetched for
            // its settings is handed over the same way, fetched once.
            let say = |line: &str| println!("{line}");
            let (outcome, carried) = if let Some(file) = file {
                let sealed =
                    std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
                let carried = if settings {
                    Some(backup::contents(&key, &sealed)?.settings)
                } else {
                    None
                };
                println!("Restoring {}.", file.display());
                (backup::request_restore(data, &sealed, say)?, carried)
            } else {
                let enrolment = enrolled()?;
                let id = match id {
                    Some(id) => id,
                    None => backup::list(&enrolment)?
                        .into_iter()
                        .find(|one| one.key_id == key.id())
                        .map(|one| one.id)
                        .ok_or_else(|| {
                            anyhow!("OmniMem Cloud holds no backup this instance's key opens")
                        })?,
                };
                println!("Restoring {id}.");
                if settings {
                    let (_, sealed) = backup::fetch_for_key(&enrolment, &id, &key)?;
                    let carried = backup::contents(&key, &sealed)?.settings;
                    (backup::request_restore(data, &sealed, say)?, Some(carried))
                } else {
                    (backup::request(data, "restore", Some(&id), say)?, None)
                }
            };
            if !outcome.ok {
                bail!("{}", outcome.message);
            }
            println!("{}", outcome.message);
            if let Some(carried) = carried {
                apply_settings(&carried, settings_file, data)?;
            }
        }
        BackupAction::Download {
            backup: id,
            out,
            force,
        } => {
            let enrolment = enrolled()?;
            let id = match id {
                Some(id) => id,
                None => backup::list(&enrolment)?
                    .into_iter()
                    .next()
                    .map(|one| one.id)
                    .ok_or_else(|| anyhow!("OmniMem Cloud holds no backups for your account"))?,
            };
            let out = out.unwrap_or_else(|| PathBuf::from(format!("omnimem-backup-{id}.ombak")));
            not_there(&out, force)?;
            let (stored, sealed) = backup::fetch(&enrolment, &id)?;
            std::fs::write(&out, &sealed).with_context(|| format!("writing {}", out.display()))?;
            println!(
                "Saved {id}, made {}, to {} ({:.1} MB).",
                utc(stored.created_at),
                out.display(),
                sealed.len() as f64 / (1024.0 * 1024.0)
            );
            println!("It is still sealed: it opens with your recovery code and nothing else.");
            println!("On another machine: omnimem cloud backup setup --code …, then");
            println!(
                "omnimem cloud backup restore --file {} --settings",
                out.display()
            );
        }
        BackupAction::Open {
            file,
            out,
            code,
            code_stdin,
            force,
        } => {
            let key = match recovery_code(code, code_stdin)? {
                Some(code) => backup::BackupKey::from_code(&code)?,
                None => need_key()?,
            };
            let sealed =
                std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let opened = backup::contents(&key, &sealed)?;
            std::fs::create_dir_all(&out)?;
            let (store, env) = (out.join("backup.json"), out.join("settings.env"));
            not_there(&store, force)?;
            not_there(&env, force)?;
            private_file(&store, &opened.backup)?;
            private_file(
                &env,
                omnimem_core::env::render_settings(&opened.settings).as_bytes(),
            )?;
            println!("Wrote {} and {}.", store.display(), env.display());
            println!(
                "Both are plain now: every memory, and {} settings with their secrets. Only you can read them, and they are yours to delete.",
                opened.settings.len()
            );
        }
    }
    Ok(())
}

/// One RSS cycle by hand, or a dry run of what one would ingest.
fn rss(db: &Path, dry_run: bool) -> Result<()> {
    let engine = Arc::new(open_engine(db)?);
    let ingester = Ingester::new(engine, RssConfig::from_env(data_dir(db).join("feeds.yml")))
        .map_err(|e| anyhow!("starting the RSS ingester: {e}"))?;
    let result = if dry_run {
        ingester.preview()
    } else {
        ingester.ingest_all()
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    if result["status"] == "error" {
        bail!("RSS cycle failed; see the feed report above");
    }
    Ok(())
}

fn import(db: &Database, file: &Path, no_embed: bool) -> Result<()> {
    let started = Instant::now();
    eprintln!(
        "importing into {} (from {})",
        db.path.display(),
        db.chosen_by
    );
    let backup = read_backup(file).with_context(|| format!("reading {}", file.display()))?;
    let store = Store::open(&db.path).with_context(|| format!("opening {}", db.path.display()))?;
    // This store isn't opened through an engine, so it reads AUDIT_LOG itself.
    store.set_audit_level(omnimem_engine::audit_level_from_env());
    let _audit = omnimem_store::enter(omnimem_store::Actor::Import, "");
    let embedder = if no_embed {
        None
    } else {
        Some(load_embedder()?)
    };
    let mut last = Instant::now();
    let mut progress = |done: usize, total: usize| {
        if done == total || last.elapsed().as_millis() >= 250 {
            eprint!("\rembedding {done}/{total}");
            let _ = std::io::stderr().flush();
            last = Instant::now();
        }
    };
    let report = store.restore_backup(
        &backup,
        embedder.as_ref().map(|e| e as &dyn TextEmbedder),
        &mut progress,
    )?;
    if report.embedded > 0 {
        eprintln!();
    }
    omnimem_engine::migrate_project_domains(&store).context("seeding project domains")?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if let Some(feeds) = &backup.feeds {
        import_feeds(&feeds_path(&db.path), feeds)?;
    }
    if let Some(rows) = &backup.audit {
        let (added, skipped) = store.merge_audit(rows)?;
        eprintln!("audit log: {added} rows added, {skipped} already there");
    }
    if let Some(section) = &backup.daydream {
        // Through the scrub gate, as everything read from a session log is.
        let gate = omnimem_engine::scrub_gate(&store)?;
        let restored = store.restore_daydream(
            section,
            &gate,
            omnimem_engine::transcript_retention_from_env(),
        )?;
        eprintln!(
            "session logs: {} sessions and {} signals added, {} sessions already there",
            restored.sessions, restored.signals, restored.sessions_already_present
        );
        if restored.fingerprints_other_salt > 0 {
            eprintln!(
                "{} registered secrets came from another store and can't be matched here: register them again",
                restored.fingerprints_other_salt
            );
        }
    }
    eprintln!(
        "imported {} into {} in {:.1}s",
        file.display(),
        db.path.display(),
        started.elapsed().as_secs_f64()
    );
    if no_embed {
        eprintln!(
            "nothing was embedded, so recall can't find these until it's imported again without --no-embed"
        );
    } else {
        eprintln!(
            "a server already running on this database finds them on its next recall, no restart needed"
        );
    }
    Ok(())
}

/// Add a backup's feeds to the reading list. The running server notices the
/// changed file and its next RSS cycle mirrors the list for the skill
/// compiler, so nothing else needs telling.
fn import_feeds(path: &Path, feeds: &[serde_json::Value]) -> Result<()> {
    use omnimem_engine::feeds_file;
    let existing = feeds_file::load(path).map_err(|e| anyhow!(e))?;
    let (merged, report) = feeds_file::merge(&existing, feeds);
    if report.added > 0 {
        feeds_file::save(path, &merged).map_err(|e| anyhow!(e))?;
    }
    eprintln!(
        "RSS feeds: {} in the backup, {} added to {}, {} already listed, {} invalid",
        report.in_backup,
        report.added,
        path.display(),
        report.already_present,
        report.invalid
    );
    Ok(())
}

fn export(db: &Database, file: &Path, include_feeds: bool, include_audit: bool) -> Result<()> {
    eprintln!(
        "exporting from {} (from {})",
        db.path.display(),
        db.chosen_by
    );
    let store = Store::open(&db.path)?;
    let mut dump = store.dump()?;
    if include_feeds {
        let path = feeds_path(&db.path);
        let feeds = omnimem_engine::feeds_file::load(&path).map_err(|e| anyhow!(e))?;
        let plural = if feeds.len() == 1 { "" } else { "s" };
        eprintln!(
            "including {} RSS feed{plural} from {}",
            feeds.len(),
            path.display()
        );
        dump.feeds = Some(feeds.into_iter().map(serde_json::Value::Object).collect());
    }
    if include_audit {
        let rows = store.export_audit()?;
        let plural = if rows.len() == 1 { "" } else { "s" };
        eprintln!("including {} audit log row{plural}", rows.len());
        dump.audit = Some(rows);
    }
    write_backup(file, &dump)?;
    eprintln!("wrote {} keys to {}", dump.data.len(), file.display());
    Ok(())
}

/// The audit log, newest first, as a table or one JSON object a line.
fn audit_log(
    db: &Path,
    key: Option<String>,
    since: Option<String>,
    actor: Option<String>,
    action: Option<String>,
    limit: usize,
    json: bool,
) -> Result<()> {
    let store = Store::open(db)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let since = since
        .map(|raw| {
            omnimem_engine::parse_when(&raw, now).ok_or_else(|| {
                anyhow!("can't read --since {raw:?}: try 7d, 12h, 2026-11-03 or 2026-11-03T14:30")
            })
        })
        .transpose()?;
    if let Some(actor) = &actor
        && omnimem_store::Actor::parse(actor).is_none()
    {
        bail!(
            "--actor {actor:?} isn't one of mcp, panel, hook, maintenance, enrichment, rss, cli or import"
        );
    }
    let rows = store.audit_entries(&omnimem_store::AuditQuery {
        key,
        actor: actor.map(|a| a.to_ascii_lowercase()),
        action,
        since,
        limit: limit.max(1),
        ..Default::default()
    })?;
    if rows.is_empty() && !json {
        let level = omnimem_engine::audit_level_from_env();
        if level == omnimem_engine::AuditLevel::Off && store.audit_count()? == 0 {
            eprintln!(
                "the audit log is empty, and AUDIT_LOG is off: set it to lifecycle (the default, by leaving it unset), writes or full to start keeping one"
            );
        } else {
            eprintln!("no audit rows match");
        }
        return Ok(());
    }
    for row in rows {
        if json {
            println!("{}", row.to_json());
            continue;
        }
        let when = chrono::Local
            .timestamp_opt(row.at as i64, 0)
            .single()
            .map_or_else(String::new, |t| t.format("%Y-%m-%d %H:%M:%S").to_string());
        let who = if row.client.is_empty() {
            row.actor.clone()
        } else {
            format!("{} ({})", row.actor, row.client)
        };
        let change = omnimem_engine::change_summary(&row.from, &row.to, 60);
        let reason = if row.reason.is_empty() {
            String::new()
        } else {
            format!("  [{}]", row.reason)
        };
        println!(
            "{when}  {who}  {}  {}  {change}{reason}",
            row.action, row.key
        );
    }
    Ok(())
}

/// List the open and pending contradictions, or act on one.
fn contradictions(db: &Path, action: Option<ContradictionAction>, json: bool) -> Result<()> {
    let engine = hook::open_engine_without_embedder(db)?;
    let say = |result: serde_json::Value| {
        if json {
            println!("{result}");
        } else {
            println!("{}", result["status"].as_str().unwrap_or("done"));
        }
    };
    match action {
        None => {
            let open = engine.open_contradictions().map_err(|e| anyhow!("{e}"))?;
            let pending = engine.pending_resolutions().map_err(|e| anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::json!({"open": open, "pending": pending}));
                return Ok(());
            }
            let snippet = |v: &serde_json::Value| {
                v.as_str()
                    .unwrap_or("")
                    .chars()
                    .take(70)
                    .collect::<String>()
                    .replace('\n', " ")
            };
            if open.is_empty() && pending.is_empty() {
                eprintln!("no contradictions in dispute");
            }
            for pair in &open {
                println!(
                    "open     {}  {}",
                    pair["key_a"].as_str().unwrap_or(""),
                    snippet(&pair["content_a"])
                );
                println!(
                    "         {}  {}",
                    pair["key_b"].as_str().unwrap_or(""),
                    snippet(&pair["content_b"])
                );
            }
            for p in &pending {
                if p["conflict"] == true {
                    println!(
                        "pending  {}  {}  resolved differently on two machines: `omnimem telepathy status` lists both",
                        p["key_a"].as_str().unwrap_or(""),
                        p["key_b"].as_str().unwrap_or(""),
                    );
                    continue;
                }
                let winner = p["winner"]
                    .as_str()
                    .filter(|w| !w.is_empty())
                    .map_or(String::new(), |w| format!(", {w} is current"));
                println!(
                    "pending  {}  {}  {}{winner}",
                    p["key_a"].as_str().unwrap_or(""),
                    p["key_b"].as_str().unwrap_or(""),
                    p["outcome"].as_str().unwrap_or(""),
                );
            }
            Ok(())
        }
        Some(ContradictionAction::Resolve {
            key_a,
            key_b,
            outcome,
            winner,
            reason,
            retire_loser,
        }) => {
            let retire = omnimem_engine::Retire::parse(retire_loser.as_deref().unwrap_or("no"))
                .map_err(|e| anyhow!("{e}"))?;
            let request = omnimem_engine::ResolveRequest::new(
                &key_a,
                &key_b,
                &outcome,
                winner.as_deref(),
                reason.as_deref(),
                retire,
            )
            .map_err(|e| anyhow!("{e}"))?;
            in_person::confirm(&format!("resolve this pair as {outcome}"), &key_a)?;
            say(engine
                .resolve_contradiction(&request, "cli")
                .map_err(|e| anyhow!("{e}"))?);
            Ok(())
        }
        Some(ContradictionAction::Accept { all: true, .. }) => {
            // Proposals only: a telepathy conflict needs a side chosen.
            let shown: Vec<(String, String)> = engine
                .pending_resolutions()
                .map_err(|e| anyhow!("{e}"))?
                .iter()
                .filter(|p| p["conflict"] != true)
                .map(|p| {
                    println!(
                        "{}  {}  {}",
                        p["key_a"].as_str().unwrap_or(""),
                        p["key_b"].as_str().unwrap_or(""),
                        p["outcome"].as_str().unwrap_or(""),
                    );
                    (
                        p["key_a"].as_str().unwrap_or("").to_owned(),
                        p["key_b"].as_str().unwrap_or("").to_owned(),
                    )
                })
                .collect();
            if shown.is_empty() {
                eprintln!("no proposed resolutions are waiting");
                return Ok(());
            }
            let plural = if shown.len() == 1 { "" } else { "s" };
            in_person::confirm_batch(
                &format!("accept these {} resolution{plural}", shown.len()),
                shown.len(),
            )?;
            let done = engine
                .accept_pending_resolutions(&shown, "cli")
                .map_err(|e| anyhow!("{e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "status": "accepted",
                        "accepted": done.accepted,
                        "gone": done.gone,
                        "skipped": done.skipped,
                    })
                );
            } else {
                println!("accepted {}", done.accepted);
                if done.gone > 0 {
                    println!("{} had already gone", done.gone);
                }
                if done.skipped > 0 {
                    println!(
                        "{} no longer fit their pair and were left: `omnimem contradictions` lists them",
                        done.skipped
                    );
                }
            }
            Ok(())
        }
        Some(ContradictionAction::Accept { key_a, key_b, .. }) => {
            // clap requires both unless --all, handled above.
            let (Some(key_a), Some(key_b)) = (key_a, key_b) else {
                bail!("name the pair, or pass --all");
            };
            in_person::confirm("accept this resolution", &key_a)?;
            match engine
                .accept_pending_resolution(&key_a, &key_b, "cli")
                .map_err(|e| anyhow!("{e}"))?
            {
                Some(result) => say(result),
                None => bail!("no pending resolution for that pair (it may have expired)"),
            }
            Ok(())
        }
        Some(ContradictionAction::Discard { key_a, key_b }) => {
            if !engine
                .discard_pending_resolution(&key_a, &key_b)
                .map_err(|e| anyhow!("{e}"))?
            {
                bail!("no pending resolution for that pair");
            }
            say(serde_json::json!({"status": "discarded"}));
            Ok(())
        }
    }
}

fn stats(db: &Path) -> Result<()> {
    let store = Store::open(db)?;
    println!("{:<12} {:>8} {:>8}", "namespace", "records", "vectors");
    for (namespace, records) in store.count_all_records()? {
        println!(
            "{:<12} {:>8} {:>8}",
            namespace.as_str(),
            records,
            store.vector_count(namespace)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn search(
    db: &Path,
    query: &str,
    namespace: &str,
    top_k: usize,
    projects: Vec<String>,
    all_states: bool,
    as_of: omnimem_engine::AsOf,
    json: bool,
) -> Result<()> {
    let namespace: Namespace = namespace.parse().map_err(|e| anyhow!("{e}"))?;
    let store = Store::open(db)?;
    let embedder = load_embedder()?;
    let vector = embedder.embed_queries(&[query])?.pop().unwrap_or_default();
    let filter = SearchFilter {
        states: if all_states {
            Vec::new()
        } else {
            vec!["active".into(), "deprioritised".into()]
        },
        projects,
        // `omnimem search` is a raw look at the store, so it shows every
        // trust; each hit says which.
        trusts: Vec::new(),
        valid_at: as_of.valid_at,
        known_at: as_of.known_at,
    };
    for hit in store.search(namespace, &vector, top_k, &filter, None)? {
        // The store's rows are a superset when both times are given.
        if let Some(valid) = as_of.valid_at
            && !omnimem_store::valid_at_as_known(&hit.fields, valid, as_of.known_at)
        {
            continue;
        }
        let text = hit
            .fields
            .get("content")
            .or_else(|| hit.fields.get("name"))
            .map_or("", String::as_str);
        let snippet: String = text
            .chars()
            .take(100)
            .collect::<String>()
            .replace('\n', " ");
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "key": hit.key,
                    "similarity": hit.similarity(),
                    "snippet": snippet,
                    "valid_to": omnimem_store::valid_to_of(&hit.fields).and_then(omnimem_engine::validity::iso),
                    "retired_at": omnimem_store::retired_at_of(&hit.fields).and_then(omnimem_engine::validity::iso),
                })
            );
        } else {
            println!("{:.4}  {}  {}", hit.similarity(), hit.key, snippet);
        }
    }
    Ok(())
}

fn embed(text: &str) -> Result<()> {
    let embedder = load_embedder()?;
    let vector = embedder.embed(text)?;
    let head: Vec<String> = vector.iter().take(8).map(|x| format!("{x:.6}")).collect();
    println!("dimension {}: [{}, ...]", vector.len(), head.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use clap::Parser;
    use clap::error::ErrorKind;

    use super::{
        Cli, Command, ContradictionAction, Database, SettingsFile, address_from, hook, logs_cli,
        resolve_db,
    };

    /// The command line `omnimem <args>` as clap reads it.
    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("omnimem").chain(args.iter().copied()))
    }

    fn command(args: &[&str]) -> Command {
        match parse(args) {
            Ok(cli) => cli.command.expect("a command"),
            Err(error) => panic!("{args:?}: {error}"),
        }
    }

    fn refusal(args: &[&str]) -> ErrorKind {
        match parse(args) {
            Ok(_) => panic!("{args:?} was accepted"),
            Err(error) => error.kind(),
        }
    }

    #[test]
    fn the_database_is_named_before_the_command_or_after_it() {
        for args in [
            ["--db", "/srv/omnimem.db", "stats"],
            ["stats", "--db", "/srv/omnimem.db"],
        ] {
            let cli = parse(&args).unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(cli.db.as_deref(), Some(Path::new("/srv/omnimem.db")));
            assert!(matches!(cli.command, Some(Command::Stats)));
        }
        assert_eq!(refusal(&["stats", "--db"]), ErrorKind::InvalidValue);
        assert_eq!(
            refusal(&["forget-everything"]),
            ErrorKind::InvalidSubcommand
        );
        assert_eq!(refusal(&["import"]), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn a_database_named_on_the_command_line_is_the_one_used() {
        let named = |settings: &SettingsFile| {
            resolve_db(Some(PathBuf::from("/srv/omnimem.db")), settings).unwrap()
        };
        for settings in [
            SettingsFile::None,
            SettingsFile::Loaded(PathBuf::from("/etc/omnimem/omnimem.env")),
        ] {
            let db = named(&settings);
            assert_eq!(db.path, Path::new("/srv/omnimem.db"));
            assert_eq!(db.chosen_by, "--db or OMNIMEM_DB");
        }
    }

    #[test]
    fn a_missing_database_is_refused_with_how_it_was_chosen_and_how_to_make_one() {
        let dir = std::env::temp_dir().join(format!("omnimem-main-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database {
            path: dir.join("omnimem.db"),
            chosen_by: "OMNIMEM_DB in /etc/omnimem/omnimem.env".into(),
        };
        let plain = db.must_exist(None).unwrap_err().to_string();
        assert_eq!(
            plain,
            format!(
                "there's no OmniMem database at {} (from OMNIMEM_DB in /etc/omnimem/omnimem.env). \
                 Point at yours with --db <file> or OMNIMEM_DB",
                db.path.display()
            )
        );
        let hinted = db
            .must_exist(Some("pass --create to start a new one there"))
            .unwrap_err()
            .to_string();
        assert_eq!(
            hinted,
            format!("{plain}, or pass --create to start a new one there")
        );
        std::fs::write(&db.path, b"").unwrap();
        assert!(db.must_exist(None).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn install_hooks_writes_for_one_client_at_a_time() {
        let clients = [
            "--opencode",
            "--vibe",
            "--codex",
            "--kiro",
            "--cursor",
            "--hermes",
        ];
        for (at, first) in clients.iter().enumerate() {
            // Hermes keeps its hooks with its profile, never with a project.
            if *first == "--hermes" {
                assert_eq!(
                    refusal(&["install-hooks", first, "--project"]),
                    ErrorKind::ArgumentConflict
                );
                assert!(matches!(
                    command(&["install-hooks", first, "--dry-run"]),
                    Command::InstallHooks {
                        hermes: true,
                        dry_run: true,
                        ..
                    }
                ));
            } else {
                assert!(matches!(
                    command(&["install-hooks", first, "--project", "--dry-run"]),
                    Command::InstallHooks {
                        project: true,
                        dry_run: true,
                        ..
                    }
                ));
            }
            for second in &clients[at + 1..] {
                for pair in [[first, second], [second, first]] {
                    assert_eq!(
                        refusal(&["install-hooks", pair[0], pair[1]]),
                        ErrorKind::ArgumentConflict,
                        "{pair:?}"
                    );
                }
            }
        }
        assert!(matches!(
            command(&["install-hooks"]),
            Command::InstallHooks {
                project: false,
                dry_run: false,
                opencode: false,
                vibe: false,
                codex: false,
                kiro: false,
                cursor: false,
                hermes: false,
            }
        ));
    }

    #[test]
    fn a_hook_is_the_pre_tool_use_guard_for_claude_code_unless_it_says() {
        assert!(matches!(
            command(&["hook"]),
            Command::Hook {
                event: hook::Event::PreToolUse,
                project: None,
                agent: hook::Agent::ClaudeCode,
            }
        ));
        let Command::Hook {
            event,
            project,
            agent,
        } = command(&[
            "hook",
            "session-start",
            "--agent",
            "kiro",
            "--project",
            "tide-tables",
        ])
        else {
            panic!("not a hook");
        };
        assert!(matches!(event, hook::Event::SessionStart));
        assert!(matches!(agent, hook::Agent::Kiro));
        assert_eq!(project.as_deref(), Some("tide-tables"));
        assert_eq!(
            refusal(&["hook", "session-middle"]),
            ErrorKind::InvalidValue
        );
        assert_eq!(
            refusal(&["hook", "--agent", "netscape"]),
            ErrorKind::InvalidValue
        );
    }

    #[test]
    fn retiring_the_loser_deprioritises_it_unless_told_to_archive() {
        let retire = |extra: &[&str]| {
            let mut args = vec![
                "contradictions",
                "resolve",
                "a",
                "b",
                "--outcome",
                "supersedes",
            ];
            args.extend(extra);
            match command(&args) {
                Command::Contradictions {
                    action: Some(ContradictionAction::Resolve { retire_loser, .. }),
                    ..
                } => retire_loser,
                _ => panic!("not a resolve"),
            }
        };
        assert_eq!(retire(&[]), None);
        assert_eq!(retire(&["--retire-loser"]).as_deref(), Some("deprioritise"));
        assert_eq!(
            retire(&["--retire-loser", "archive"]).as_deref(),
            Some("archive")
        );
        assert_eq!(
            retire(&["--retire-loser", "--winner", "a"]).as_deref(),
            Some("deprioritise"),
            "the next flag isn't taken for its value"
        );
        // --outcome is the one thing a resolution can't go without.
        assert_eq!(
            refusal(&["contradictions", "resolve", "a", "b"]),
            ErrorKind::MissingRequiredArgument
        );
        // --json is read wherever it is put.
        for args in [
            &["contradictions", "--json"][..],
            &["contradictions", "discard", "a", "b", "--json"],
            &["contradictions", "--json", "discard", "a", "b"],
        ] {
            assert!(
                matches!(command(args), Command::Contradictions { json: true, .. }),
                "{args:?}"
            );
        }
    }

    #[test]
    fn search_and_audit_start_from_their_documented_defaults() {
        let Command::Search {
            query,
            namespace,
            top_k,
            project,
            all_states,
            valid_at,
            known_at,
            json,
        } = command(&["search", "where the tide tables come from"])
        else {
            panic!("not a search");
        };
        assert_eq!(query, "where the tide tables come from");
        assert_eq!((namespace.as_str(), top_k), ("episodic", 10));
        assert!(project.is_empty() && !all_states && !json);
        assert_eq!((valid_at, known_at), (None, None));
        let Command::Search { project, .. } =
            command(&["search", "tides", "--project", "alpha", "--project", "beta"])
        else {
            panic!("not a search");
        };
        assert_eq!(project, ["alpha", "beta"]);

        assert!(matches!(
            command(&["audit"]),
            Command::Audit {
                key: None,
                since: None,
                actor: None,
                action: None,
                limit: 50,
                json: false,
            }
        ));
        assert_eq!(
            refusal(&["audit", "--limit", "a few"]),
            ErrorKind::ValueValidation
        );
    }

    #[test]
    fn logs_import_reads_a_path_one_client_or_all_of_them() {
        fn import<'a>(args: &[&'a str]) -> Vec<&'a str> {
            let mut all = vec!["logs", "import"];
            all.extend(args);
            all
        }
        assert!(matches!(
            command(&import(&["talk.jsonl", "--client", "codex"])),
            Command::Logs {
                action: logs_cli::LogsCommand::Import {
                    path: Some(_),
                    client: Some(_),
                    all: false,
                    project: None,
                    json: false,
                }
            }
        ));
        assert!(matches!(
            command(&import(&["--all", "--project", "tide-tables", "--json"])),
            Command::Logs {
                action: logs_cli::LogsCommand::Import {
                    path: None,
                    client: None,
                    all: true,
                    project: Some(_),
                    json: true,
                }
            }
        ));
        assert_eq!(
            refusal(&import(&["talk.jsonl", "--all"])),
            ErrorKind::ArgumentConflict
        );
        assert_eq!(
            refusal(&import(&["--all", "--client", "codex"])),
            ErrorKind::ArgumentConflict
        );
        // A scan is of something.
        assert_eq!(
            refusal(&["logs", "scan"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn the_admin_link_goes_where_a_browser_can_reach_the_server() {
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(
            address_from([None, None], None, None, false),
            "http://127.0.0.1:8765"
        );
        assert_eq!(
            address_from([None, None], None, some("9000"), true),
            "https://127.0.0.1:9000"
        );
        // The name the certificate is for, on the port the authority
        // reached it by, not the one behind a forward.
        assert_eq!(
            address_from(
                [None, None],
                some("OmniMem.example.com, b.example.com"),
                some("8765"),
                true
            ),
            "https://omnimem.example.com"
        );
        assert_eq!(
            address_from(
                [
                    some("*, https://mcp.example.com:8443"),
                    some("https://other.example.com")
                ],
                some("omnimem.example.com"),
                None,
                true
            ),
            "https://mcp.example.com:8443",
            "a public address that is spelt out wins"
        );
    }
}
