//! The parts of the desktop app with no GUI in them: what the tray says and
//! where the settings panel is.

use omnimem_app::ServiceState;

use crate::clients::{Client, Presence, host_of};

/// A client whose session logs are read, as the adapters name it. (`Client`
/// here is a client OmniMem is added to.)
pub use omnimem_transcripts::Client as Source;

/// The server's address, which the settings panel sits under at `/admin`,
/// from the MCP URL the services report.
pub fn server_base(mcp_url: &str) -> &str {
    mcp_url.strip_suffix("/mcp").unwrap_or(mcp_url)
}

/// Where the tray icon's file goes inside a Flatpak: the one part of the
/// runtime folder the sandbox shares with the desktop. `None` outside one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn flatpak_icon_dir(
    flatpak_id: Option<std::ffi::OsString>,
    runtime_dir: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let (id, runtime) = (flatpak_id?, runtime_dir?);
    (!id.is_empty() && !runtime.is_empty())
        .then(|| std::path::PathBuf::from(runtime).join("app").join(id))
}

/// What starts the app at login, as a program and its arguments. Inside a
/// Flatpak the autostart entry is run from outside the sandbox, where
/// `/app/bin` doesn't exist, so it goes through `flatpak run`.
pub fn login_command(flatpak_id: Option<&str>, exe: &str) -> (String, Vec<String>) {
    match flatpak_id.filter(|id| !id.is_empty()) {
        Some(id) => (
            "flatpak".to_owned(),
            ["run", "--command=omnimem", id, "desktop"]
                .map(str::to_owned)
                .to_vec(),
        ),
        None => (exe.to_owned(), vec!["desktop".to_owned()]),
    }
}

/// What the panel says when nothing on the desktop shows tray icons.
pub const NO_TRAY: &str = "Nothing on this desktop shows tray icons, so OmniMem's \
    menu has nowhere to go. On GNOME, install the \"AppIndicator and \
    KStatusNotifierItem Support\" extension (gnome-shell-extension-appindicator) and \
    restart OmniMem. Until then OmniMem keeps running without an icon, and opening \
    OmniMem again brings this panel back.";

/// A client's menu item, its text and whether it can be clicked, from what
/// the client's settings hold (`None` until the services are running),
/// whether a change is under way, whether this run made one (so the client
/// needs a restart) and the last change's error.
pub fn client_item(
    client: Client,
    presence: Option<&Presence>,
    busy: bool,
    changed: bool,
    error: Option<&str>,
) -> (String, bool) {
    let name = client.name();
    if matches!(
        client,
        Client::OpenCodeHooks | Client::VibeHooks | Client::CodexHooks | Client::KiroHooks
    ) {
        // Codex runs a new hook only once it's been trusted, which it asks
        // about when it starts.
        let then = if client == Client::CodexHooks {
            "restart it and trust them"
        } else {
            "restart it to load them"
        };
        return hooks_item(name, then, presence, busy, changed, error);
    }
    if busy {
        return (format!("Adding OmniMem to {name}…"), false);
    }
    let (text, enabled) = match presence {
        None => (format!("Add to {name}"), false),
        Some(Presence::NotInstalled) => (format!("{name} not found"), false),
        Some(Presence::Unreadable(_)) => (format!("{name}: settings unreadable"), false),
        Some(Presence::Absent) => (format!("Add to {name}"), true),
        Some(Presence::Here) if changed => (format!("✓ In {name} (restart it to connect)"), false),
        Some(Presence::Here) => (format!("✓ In {name}"), false),
        Some(Presence::Elsewhere { target, .. }) => (
            format!("Switch {name} here (now {})", host_of(target)),
            true,
        ),
        Some(Presence::OldToken { .. }) if client == Client::OpenCode => {
            (format!("Update authentication in {name}"), true)
        }
        Some(Presence::OldToken { .. }) => (format!("Update the token in {name}"), true),
    };
    match error {
        Some(error) if enabled => (format!("{text} (failed: {})", clip(error, 60)), true),
        _ => (text, enabled),
    }
}

/// Whether a client's item belongs in the menu: only when the client is
/// installed and still needs something doing (OmniMem added, its entry
/// switched or its token updated, or settings that couldn't be read). One
/// that isn't installed, or already points here, is left out, and so is
/// every client until the services are running and its settings have been
/// read. An item this run just changed stays, to say the client needs a
/// restart (and, for Codex's hooks, trusting them).
pub fn client_item_shown(presence: Option<&Presence>, busy: bool, changed: bool) -> bool {
    busy || changed
        || matches!(
            presence,
            Some(
                Presence::Absent
                    | Presence::Elsewhere { .. }
                    | Presence::OldToken { .. }
                    | Presence::Unreadable(_)
            )
        )
}

/// The item for OmniMem's hooks in a client (OpenCode's plugin, Vibe's
/// hooks.toml, Codex's hooks.json). It sits under the client's own item,
/// which already says when the client isn't here, so this one just stays
/// greyed out then. `then` is what's left to do once they've been written.
fn hooks_item(
    name: &str,
    then: &str,
    presence: Option<&Presence>,
    busy: bool,
    changed: bool,
    error: Option<&str>,
) -> (String, bool) {
    if busy {
        return (format!("Adding OmniMem's hooks to {name}…"), false);
    }
    let (text, enabled) = match presence {
        None | Some(Presence::NotInstalled) => (format!("Add hooks to {name}"), false),
        Some(Presence::Unreadable(why)) => (format!("{name} hooks: {}", clip(why, 50)), false),
        Some(Presence::Absent) => (format!("Add hooks to {name}"), true),
        Some(Presence::Here) if changed => (format!("✓ Hooks in {name} ({then})"), false),
        Some(Presence::Here) => (format!("✓ Hooks in {name}"), false),
        Some(Presence::Elsewhere { .. } | Presence::OldToken { .. }) => {
            (format!("Update hooks in {name}"), true)
        }
    };
    match error {
        Some(error) if enabled => (format!("{text} (failed: {})", clip(error, 60)), true),
        _ => (text, enabled),
    }
}

/// At most `max` characters of `text`, with an ellipsis if any were cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// The tray's status line.
pub fn status_line(state: &ServiceState) -> String {
    match state {
        ServiceState::Starting => "OmniMem: starting…".to_owned(),
        ServiceState::Running { memories, .. } => format!(
            "OmniMem: running, {memories} {}",
            if *memories == 1 { "memory" } else { "memories" }
        ),
        ServiceState::Failed(_) => "OmniMem: stopped with an error".to_owned(),
        ServiceState::Stopped => "OmniMem: stopped".to_owned(),
    }
}

/// The menu item that opens the release page.
pub fn update_item_text(latest: &str) -> String {
    format!("Update available: {latest}…")
}

/// The tray icon's tooltip, saying so when a newer release is out.
pub fn tooltip(update: Option<&str>) -> String {
    match update {
        Some(latest) => format!("OmniMem: {latest} is out"),
        None => "OmniMem".to_owned(),
    }
}

/// Where OmniMem's hook that reports a session ending stands in a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndHook {
    /// The client has none, or this app can't use it (inside the Flatpak).
    None,
    /// In place.
    Ready,
    /// Not there, and this app puts it there when the reading is switched on.
    Addable,
    /// Not there, and something else comes first: these words say what.
    Needs(String),
}

/// One client whose session logs OmniMem reads, as the tray shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogClient {
    pub source: Source,
    /// One of the folders it keeps sessions in is on this machine.
    pub installed: bool,
    pub hook: EndHook,
    /// The person's own switch for reading its sessions as each ends: on
    /// until they turn it off.
    pub after_sessions: bool,
    /// How many days of sessions the client keeps, when it deletes them.
    pub keeps_days: Option<u64>,
}

impl LogClient {
    /// Whether its sessions are being read as each one ends: the setting,
    /// the person's switch and the hook all have to be there.
    pub fn reading_after_sessions(&self, hooks_mode: bool) -> bool {
        hooks_mode && self.after_sessions && self.hook == EndHook::Ready
    }
}

/// What the Session logs submenu is drawn from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogsStatus {
    /// `DAYDREAM=off`: nothing is read.
    pub off: bool,
    /// `DAYDREAM=hooks`, as the settings file now says.
    pub hooks_mode: bool,
    pub clients: Vec<LogClient>,
    /// The offer to have Claude Code keep sessions longer has been answered.
    pub retention_asked: bool,
}

/// How long the tray offers to have Claude Code keep its sessions.
pub const KEEP_DAYS: u64 = omnimem_app::daydream::KEEP_DAYS;

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What a read found, for the menu: counts and nothing from a session.
pub fn import_summary(new: usize, carried_on: usize, unreadable: usize) -> String {
    let mut parts = Vec::new();
    if new > 0 {
        parts.push(count(new, "new session", "new sessions"));
    }
    if carried_on > 0 {
        parts.push(format!("{carried_on} carried on"));
    }
    if parts.is_empty() {
        parts.push("nothing new".to_owned());
    }
    if unreadable > 0 {
        parts.push(format!(
            "{} couldn't be read",
            count(unreadable, "file", "files")
        ));
    }
    parts.join(", ")
}

/// What Daydream now did, for the menu.
pub fn daydream_summary(new_sessions: usize, suggestions: usize) -> String {
    match (new_sessions, suggestions) {
        (0, 0) => "nothing new".to_owned(),
        (n, 0) => format!(
            "{}, nothing to suggest",
            count(n, "new session", "new sessions")
        ),
        (0, s) => format!("{} in Settings", count(s, "suggestion", "suggestions")),
        (n, s) => format!(
            "{}, {} in Settings",
            count(n, "new session", "new sessions"),
            count(s, "suggestion", "suggestions")
        ),
    }
}

/// An item that starts some work: its text and whether it can be clicked,
/// from its name, whether the work is under way and how it last went.
fn work_item(
    name: &str,
    doing: &str,
    busy: bool,
    last: Option<&Result<String, String>>,
) -> (String, bool) {
    if busy {
        return (doing.to_owned(), false);
    }
    match last {
        None => (name.to_owned(), true),
        Some(Ok(found)) => (format!("{name} ({found})"), true),
        Some(Err(problem)) => (format!("{name} (failed: {})", clip(problem, 60)), true),
    }
}

/// Daydream now, at the top of the Session logs submenu.
pub fn daydream_now_item(
    status: Option<&LogsStatus>,
    busy: bool,
    last: Option<&Result<String, String>>,
) -> (String, bool) {
    match status {
        // The services aren't running yet.
        None => ("Daydream now".to_owned(), false),
        Some(status) if status.off => (
            "Session logs are switched off in Settings".to_owned(),
            false,
        ),
        Some(_) => work_item("Daydream now", "Daydreaming…", busy, last),
    }
}

/// A client's Read now.
pub fn read_now_item(busy: bool, last: Option<&Result<String, String>>) -> (String, bool) {
    work_item("Read now", "Reading…", busy, last)
}

/// A client's Read after each session: its text, whether it can be clicked
/// and whether it is ticked. `None` for a client with no hook to say a
/// session has ended, which has no such item.
pub fn after_sessions_item(
    client: &LogClient,
    hooks_mode: bool,
    busy: bool,
) -> Option<(String, bool, bool)> {
    const TEXT: &str = "Read after each session";
    match &client.hook {
        EndHook::None => None,
        EndHook::Needs(what) => Some((format!("{TEXT} ({what})"), false, false)),
        EndHook::Ready | EndHook::Addable => Some((
            TEXT.to_owned(),
            !busy,
            client.reading_after_sessions(hooks_mode),
        )),
    }
}

/// The offer to have Claude Code keep its sessions for longer, made once
/// its sessions are being read as they end: the texts of the yes and the no.
/// Not inside the Flatpak, which can only read Claude Code's folder.
pub fn retention_offer(
    client: &LogClient,
    status: &LogsStatus,
    in_flatpak: bool,
) -> Option<(String, String)> {
    let days = client.keeps_days?;
    (client.source == Source::ClaudeCode
        && !in_flatpak
        && !status.retention_asked
        && days < KEEP_DAYS
        && client.reading_after_sessions(status.hooks_mode))
    .then(|| {
        (
            format!("Keep Claude Code's sessions for a year (it deletes them after {days} days)"),
            format!("Leave it at {days} days"),
        )
    })
}

/// The clients with a submenu under Session logs: the installed ones, and
/// none while nothing is read.
pub fn log_clients_shown(status: &LogsStatus) -> Vec<Source> {
    if status.off {
        return Vec::new();
    }
    status
        .clients
        .iter()
        .filter(|client| client.installed)
        .map(|client| client.source)
        .collect()
}

/// The MCP URL, once there is one to copy.
pub fn mcp_url(state: &ServiceState) -> Option<&str> {
    match state {
        ServiceState::Running { mcp_url, .. } => Some(mcp_url),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_announces_a_newer_release() {
        assert_eq!(update_item_text("7.0.7"), "Update available: 7.0.7…");
        assert_eq!(tooltip(Some("7.0.7")), "OmniMem: 7.0.7 is out");
        assert_eq!(tooltip(None), "OmniMem");
    }

    #[test]
    fn the_tray_describes_each_state() {
        let running = ServiceState::Running {
            mcp_url: "http://127.0.0.1:8765/mcp".into(),
            memories: 1,
        };
        assert_eq!(status_line(&ServiceState::Starting), "OmniMem: starting…");
        assert_eq!(status_line(&running), "OmniMem: running, 1 memory");
        assert_eq!(mcp_url(&running), Some("http://127.0.0.1:8765/mcp"));
        assert_eq!(mcp_url(&ServiceState::Starting), None);
    }

    #[test]
    fn the_panel_sits_beside_the_mcp_endpoint() {
        assert_eq!(
            server_base("http://127.0.0.1:8765/mcp"),
            "http://127.0.0.1:8765"
        );
        assert_eq!(server_base("http://[::1]:9000/mcp"), "http://[::1]:9000");
    }

    #[test]
    fn only_installed_clients_with_something_to_do_are_in_the_menu() {
        let here = Some(&Presence::Here);
        assert!(!client_item_shown(here, false, false));
        assert!(client_item_shown(here, false, true), "until it's restarted");
        assert!(client_item_shown(here, true, false));
        for presence in [None, Some(Presence::NotInstalled)] {
            assert!(
                !client_item_shown(presence.as_ref(), false, false),
                "{presence:?}"
            );
        }
        for presence in [
            Presence::Absent,
            Presence::Unreadable("bad".into()),
            Presence::Elsewhere {
                name: "omnimem".into(),
                target: "https://cloudai.example.net/mcp".into(),
            },
            Presence::OldToken {
                name: "omnimem".into(),
            },
        ] {
            assert!(
                client_item_shown(Some(&presence), false, false),
                "{presence:?}"
            );
        }
    }

    #[test]
    fn client_items_say_where_omnimem_stands() {
        let item = |presence: Option<Presence>| {
            client_item(Client::Desktop, presence.as_ref(), false, false, None)
        };
        assert_eq!(item(None), ("Add to Claude Desktop".into(), false));
        assert_eq!(
            item(Some(Presence::NotInstalled)),
            ("Claude Desktop not found".into(), false)
        );
        assert_eq!(
            item(Some(Presence::Absent)),
            ("Add to Claude Desktop".into(), true)
        );
        assert_eq!(
            item(Some(Presence::Here)),
            ("✓ In Claude Desktop".into(), false)
        );
        assert_eq!(
            item(Some(Presence::Elsewhere {
                name: "omnimem".into(),
                target: "https://cloudai.example.net/mcp".into()
            })),
            (
                "Switch Claude Desktop here (now cloudai.example.net)".into(),
                true
            )
        );
        assert_eq!(
            item(Some(Presence::OldToken {
                name: "omnimem".into()
            })),
            ("Update the token in Claude Desktop".into(), true)
        );
        assert_eq!(
            client_item(Client::Code, Some(&Presence::Here), false, true, None),
            ("✓ In Claude Code (restart it to connect)".into(), false)
        );
        assert_eq!(
            client_item(Client::Code, Some(&Presence::Absent), true, false, None),
            ("Adding OmniMem to Claude Code…".into(), false)
        );
        let long = "x".repeat(80);
        let (failed, enabled) = client_item(
            Client::Code,
            Some(&Presence::Absent),
            false,
            false,
            Some(&long),
        );
        assert!(enabled, "a failed add can be tried again");
        assert!(failed.starts_with("Add to Claude Code (failed: xxx") && failed.ends_with("…)"));
    }

    #[test]
    fn opencode_gets_an_item_for_omnimem_and_one_for_its_hooks() {
        assert_eq!(
            client_item(
                Client::OpenCode,
                Some(&Presence::Absent),
                false,
                false,
                None
            ),
            ("Add to OpenCode".into(), true)
        );
        assert_eq!(
            client_item(
                Client::OpenCode,
                Some(&Presence::NotInstalled),
                false,
                false,
                None
            ),
            ("OpenCode not found".into(), false)
        );
        let hooks = |presence: Presence, changed: bool| {
            client_item(Client::OpenCodeHooks, Some(&presence), false, changed, None)
        };
        assert_eq!(
            hooks(Presence::NotInstalled, false),
            ("Add hooks to OpenCode".into(), false)
        );
        assert_eq!(
            hooks(Presence::Absent, false),
            ("Add hooks to OpenCode".into(), true)
        );
        assert_eq!(
            hooks(Presence::Here, true),
            (
                "✓ Hooks in OpenCode (restart it to load them)".into(),
                false
            )
        );
        assert_eq!(
            hooks(Presence::Here, false),
            ("✓ Hooks in OpenCode".into(), false)
        );
        assert_eq!(
            hooks(
                Presence::Elsewhere {
                    name: "omnimem".into(),
                    target: "an older plugin".into()
                },
                false
            ),
            ("Update hooks in OpenCode".into(), true)
        );
        assert_eq!(
            hooks(
                Presence::Unreadable("omnimem.js isn't OmniMem's".into()),
                false
            ),
            ("OpenCode hooks: omnimem.js isn't OmniMem's".into(), false)
        );
        assert_eq!(
            client_item(
                Client::OpenCodeHooks,
                Some(&Presence::Absent),
                true,
                false,
                None
            ),
            ("Adding OmniMem's hooks to OpenCode…".into(), false)
        );
    }

    #[test]
    fn codex_gets_an_item_for_omnimem_and_one_for_its_hooks() {
        let item = |client, presence: Presence, changed| {
            client_item(client, Some(&presence), false, changed, None)
        };
        assert_eq!(
            item(Client::Codex, Presence::Absent, false),
            ("Add to Codex".into(), true)
        );
        assert_eq!(
            item(Client::CodexHooks, Presence::Absent, false),
            ("Add hooks to Codex".into(), true)
        );
        assert_eq!(
            item(Client::CodexHooks, Presence::Here, true),
            ("✓ Hooks in Codex (restart it and trust them)".into(), false)
        );
    }

    #[test]
    fn vibe_gets_an_item_for_omnimem_and_one_for_its_hooks() {
        let item = |client, presence: Presence, changed| {
            client_item(client, Some(&presence), false, changed, None)
        };
        assert_eq!(
            item(Client::Vibe, Presence::Absent, false),
            ("Add to Mistral Vibe".into(), true)
        );
        assert_eq!(
            item(Client::Vibe, Presence::NotInstalled, false),
            ("Mistral Vibe not found".into(), false)
        );
        assert_eq!(
            item(Client::Vibe, Presence::Here, true),
            ("✓ In Mistral Vibe (restart it to connect)".into(), false)
        );
        assert_eq!(
            item(Client::VibeHooks, Presence::Absent, false),
            ("Add hooks to Mistral Vibe".into(), true)
        );
        assert_eq!(
            item(
                Client::VibeHooks,
                Presence::Elsewhere {
                    name: "omnimem".into(),
                    target: "older hooks".into()
                },
                false
            ),
            ("Update hooks in Mistral Vibe".into(), true)
        );
        assert_eq!(
            item(Client::VibeHooks, Presence::Here, false),
            ("✓ Hooks in Mistral Vibe".into(), false)
        );
    }

    fn log_client(source: Source, hook: EndHook) -> LogClient {
        LogClient {
            source,
            installed: true,
            hook,
            after_sessions: true,
            keeps_days: (source == Source::ClaudeCode).then_some(30),
        }
    }

    #[test]
    fn only_installed_clients_get_a_session_logs_submenu() {
        let mut status = LogsStatus {
            clients: vec![
                log_client(Source::ClaudeCode, EndHook::Ready),
                LogClient {
                    installed: false,
                    ..log_client(Source::Codex, EndHook::None)
                },
                log_client(Source::Cursor, EndHook::Addable),
            ],
            ..LogsStatus::default()
        };
        assert_eq!(
            log_clients_shown(&status),
            [Source::ClaudeCode, Source::Cursor]
        );
        // With daydream off there is nothing to offer.
        status.off = true;
        assert!(log_clients_shown(&status).is_empty());
        assert_eq!(
            daydream_now_item(Some(&status), false, None),
            (
                "Session logs are switched off in Settings".to_owned(),
                false
            )
        );
    }

    #[test]
    fn daydream_now_and_read_now_say_how_the_last_one_went() {
        let status = LogsStatus::default();
        assert_eq!(
            daydream_now_item(None, false, None),
            ("Daydream now".to_owned(), false)
        );
        assert_eq!(
            daydream_now_item(Some(&status), false, None),
            ("Daydream now".to_owned(), true)
        );
        assert_eq!(
            daydream_now_item(Some(&status), true, None),
            ("Daydreaming…".to_owned(), false)
        );
        let found = Ok(daydream_summary(3, 1));
        assert_eq!(
            daydream_now_item(Some(&status), false, Some(&found)).0,
            "Daydream now (3 new sessions, 1 suggestion in Settings)"
        );
        assert_eq!(daydream_summary(0, 0), "nothing new");
        assert_eq!(daydream_summary(1, 0), "1 new session, nothing to suggest");
        assert_eq!(daydream_summary(0, 2), "2 suggestions in Settings");

        assert_eq!(read_now_item(false, None), ("Read now".to_owned(), true));
        assert_eq!(read_now_item(true, None), ("Reading…".to_owned(), false));
        assert_eq!(import_summary(0, 0, 0), "nothing new");
        assert_eq!(import_summary(2, 1, 0), "2 new sessions, 1 carried on");
        assert_eq!(
            import_summary(0, 0, 1),
            "nothing new, 1 file couldn't be read"
        );
        let failed = Err("the store is busy".to_owned());
        assert_eq!(
            read_now_item(false, Some(&failed)),
            ("Read now (failed: the store is busy)".to_owned(), true)
        );
    }

    #[test]
    fn reading_after_each_session_takes_the_setting_the_switch_and_the_hook() {
        let ready = log_client(Source::ClaudeCode, EndHook::Ready);
        // Ticked only with DAYDREAM=hooks.
        assert_eq!(
            after_sessions_item(&ready, true, false),
            Some(("Read after each session".to_owned(), true, true))
        );
        assert_eq!(
            after_sessions_item(&ready, false, false),
            Some(("Read after each session".to_owned(), true, false))
        );
        // The person's own switch, off.
        let stopped = LogClient {
            after_sessions: false,
            ..ready.clone()
        };
        assert!(!after_sessions_item(&stopped, true, false).unwrap().2);
        // A hook this app can add is offered, unticked until it is there.
        let addable = log_client(Source::Cursor, EndHook::Addable);
        assert_eq!(
            after_sessions_item(&addable, true, false),
            Some(("Read after each session".to_owned(), true, false))
        );
        // One it can't says what comes first, and can't be clicked.
        let needs = log_client(
            Source::OpenCode,
            EndHook::Needs("add OmniMem's hooks to OpenCode first".to_owned()),
        );
        assert_eq!(
            after_sessions_item(&needs, true, false),
            Some((
                "Read after each session (add OmniMem's hooks to OpenCode first)".to_owned(),
                false,
                false
            ))
        );
        // A client that can't say a session ended has no such item.
        assert_eq!(
            after_sessions_item(&log_client(Source::Codex, EndHook::None), true, false),
            None
        );
        // Nothing is clickable while a change is under way.
        assert!(!after_sessions_item(&ready, true, true).unwrap().1);
    }

    #[test]
    fn claude_codes_retention_is_offered_once_and_only_when_it_matters() {
        let claude = log_client(Source::ClaudeCode, EndHook::Ready);
        let status = LogsStatus {
            hooks_mode: true,
            clients: vec![claude.clone()],
            ..LogsStatus::default()
        };
        let (yes, no) = retention_offer(&claude, &status, false).unwrap();
        assert_eq!(
            yes,
            "Keep Claude Code's sessions for a year (it deletes them after 30 days)"
        );
        assert_eq!(no, "Leave it at 30 days");
        // Not before its sessions are being read as they end.
        let manual = LogsStatus {
            hooks_mode: false,
            ..status.clone()
        };
        assert_eq!(retention_offer(&claude, &manual, false), None);
        // Not twice.
        let asked = LogsStatus {
            retention_asked: true,
            ..status.clone()
        };
        assert_eq!(retention_offer(&claude, &asked, false), None);
        // Not when it already keeps a year or more.
        let long = LogClient {
            keeps_days: Some(400),
            ..claude.clone()
        };
        assert_eq!(retention_offer(&long, &status, false), None);
        // Not in the Flatpak, which can't write there, and not for another client.
        assert_eq!(retention_offer(&claude, &status, true), None);
        let cursor = log_client(Source::Cursor, EndHook::Ready);
        assert_eq!(retention_offer(&cursor, &status, false), None);
    }

    #[test]
    fn a_flatpak_puts_the_tray_icon_where_the_desktop_can_read_it() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(
            flatpak_icon_dir(os("com.squarecows.OmniMem"), os("/run/user/1000")),
            Some(std::path::PathBuf::from(
                "/run/user/1000/app/com.squarecows.OmniMem"
            ))
        );
        assert_eq!(flatpak_icon_dir(None, os("/run/user/1000")), None);
        assert_eq!(flatpak_icon_dir(os(""), os("/run/user/1000")), None);
        assert_eq!(flatpak_icon_dir(os("com.squarecows.OmniMem"), None), None);
    }

    #[test]
    fn a_flatpak_starts_at_login_through_flatpak_run() {
        assert_eq!(
            login_command(Some("com.squarecows.OmniMem"), "/app/bin/omnimem"),
            (
                "flatpak".to_owned(),
                [
                    "run",
                    "--command=omnimem",
                    "com.squarecows.OmniMem",
                    "desktop"
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
        for outside in [None, Some("")] {
            assert_eq!(
                login_command(outside, "/usr/bin/omnimem"),
                ("/usr/bin/omnimem".to_owned(), vec!["desktop".to_owned()])
            );
        }
    }
}
