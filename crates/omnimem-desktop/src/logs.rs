//! The tray's Session logs submenu: Daydream now, and for each client whose
//! sessions are on this machine a submenu to read them now and, where the
//! client has a hook that says a session has ended, to read each as it ends.
//!
//! Everything is read by the engine in this process, on this machine. What
//! the menu shows of a read is counts, never anything from a session.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use omnimem_app::client_files::HooksState;
use omnimem_app::opencode::PluginState;
use omnimem_app::{cursor, daydream, opencode};
use omnimem_core::env::parse_settings;
use omnimem_engine::logs::ImportOptions;
use omnimem_engine::{DaydreamMode, Engine};
use omnimem_store::Origin;
use tray_icon::menu::{CheckMenuItem, MenuId, MenuItem, PredefinedMenuItem, Submenu};

use crate::model::{self, EndHook, LogClient, LogsStatus, Source};

/// Set once the offer to have Claude Code keep sessions longer has had its
/// answer, either way, so it is made once.
const RETENTION_ASKED: &str = "meta:daydream:retention_asked";

/// What an item in the submenu asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    DaydreamNow,
    ReadNow(Source),
    /// Switch reading a client's sessions as each ends on, or off.
    AfterSessions(Source),
    /// The answer to the offer to have Claude Code keep sessions longer.
    Keep(bool),
}

/// What the work behind the menu needs.
pub struct Context {
    pub engine: Arc<Engine>,
    /// The settings file the Configuration page writes.
    pub settings_file: PathBuf,
    /// How a hook starts this program on this database.
    pub hook_base: Option<String>,
    /// OmniMem's OpenCode plugin as this app would write it.
    pub opencode_plugin: Option<String>,
    pub in_flatpak: bool,
}

/// Whether the settings say `DAYDREAM=hooks`: the settings file first,
/// since a change made from this menu is there before it is anywhere else,
/// then what this process started with.
fn hooks_mode(cx: &Context) -> bool {
    std::fs::read_to_string(&cx.settings_file)
        .ok()
        .and_then(|text| parse_settings(&text).remove("DAYDREAM"))
        .or_else(|| omnimem_core::env::var("DAYDREAM"))
        .and_then(|mode| DaydreamMode::parse(&mode))
        == Some(DaydreamMode::Hooks)
}

/// Where OmniMem's hook that reports a session ending stands in a client.
fn end_hook(cx: &Context, source: Source, allowed: bool) -> EndHook {
    // A client outside the sandbox can't run the Flatpak's omnimem.
    if cx.in_flatpak || !omnimem_engine::logs::reports_session_end(source) {
        return EndHook::None;
    }
    if !allowed {
        return EndHook::Needs("left out by DAYDREAM_SOURCES in Settings".to_owned());
    }
    match source {
        Source::ClaudeCode => {
            if daydream::claude_settings_path()
                .is_some_and(|p| daydream::claude_session_end_hook(&p))
            {
                EndHook::Ready
            } else {
                EndHook::Needs("run omnimem install-hooks first".to_owned())
            }
        }
        Source::Cursor => match (&cx.hook_base, cursor::hooks_path(None)) {
            (Some(base), Some(path)) => match cursor::hooks_state(&path, base) {
                HooksState::Current => EndHook::Ready,
                HooksState::Missing | HooksState::Outdated => EndHook::Addable,
                HooksState::Unreadable(_) => {
                    EndHook::Needs("Cursor's hooks.json can't be read".to_owned())
                }
            },
            _ => EndHook::Needs("this program wasn't found".to_owned()),
        },
        Source::OpenCode => match (&cx.opencode_plugin, opencode::plugin_path(None)) {
            (Some(plugin), Some(path))
                if opencode::plugin_state(&path, plugin) == PluginState::Current =>
            {
                EndHook::Ready
            }
            _ => EndHook::Needs("add OmniMem's hooks to OpenCode first".to_owned()),
        },
        _ => EndHook::None,
    }
}

/// Read where everything stands. Walks the clients' folders, so not on the
/// main thread.
pub fn status(cx: &Context) -> Result<LogsStatus, String> {
    let sources = cx.engine.log_sources().map_err(|e| e.to_string())?;
    let clients = Source::ALL
        .into_iter()
        .filter_map(|source| {
            let found = sources.iter().find(|s| s.client == source.id())?;
            found.reads_files.then(|| LogClient {
                source,
                installed: found.roots.iter().any(|root| root.exists),
                hook: end_hook(cx, source, found.allowed),
                after_sessions: found.after_sessions,
                keeps_days: found.keeps_days,
            })
        })
        .collect();
    Ok(LogsStatus {
        off: cx.engine.config().daydream == DaydreamMode::Off,
        hooks_mode: hooks_mode(cx),
        clients,
        retention_asked: cx
            .engine
            .store()
            .string_get(RETENTION_ASKED)
            .map_err(|e| e.to_string())?
            .is_some(),
    })
}

/// Do what an item asked, and say in a few words how it went. `status` is
/// what the menu showed when it was chosen.
pub fn perform(cx: &Context, action: Action, status: &LogsStatus) -> Result<String, String> {
    // The tray is the person at this machine, as the panel is.
    let _who = omnimem_store::enter(omnimem_store::Actor::Panel, "");
    let engine = &cx.engine;
    let said = |e: omnimem_engine::EngineError| e.to_string();
    match action {
        Action::DaydreamNow => {
            let done = engine.daydream_now(true).map_err(said)?;
            let new = done.imported.as_ref().map_or(0, |read| read.sessions_new);
            Ok(model::daydream_summary(new, done.suggestions.len()))
        }
        Action::ReadNow(source) => {
            let read = engine
                .import_client_logs(source, &ImportOptions::new(Origin::Disk))
                .map_err(said)?;
            Ok(model::import_summary(
                read.sessions_new,
                read.sessions_appended + read.sessions_updated,
                read.errors.len(),
            ))
        }
        Action::AfterSessions(source) => {
            let client = status
                .clients
                .iter()
                .find(|client| client.source == source)
                .ok_or("that client isn't one OmniMem reads")?;
            if client.reading_after_sessions(status.hooks_mode) {
                engine
                    .set_reads_after_sessions(source, false)
                    .map_err(said)?;
                return Ok("off".to_owned());
            }
            match &client.hook {
                EndHook::Ready => {}
                EndHook::Addable => add_hook(cx, source).map_err(|e| format!("{e:#}"))?,
                EndHook::None | EndHook::Needs(_) => {
                    return Err("there is no hook to hear a session end from".to_owned());
                }
            }
            engine
                .set_reads_after_sessions(source, true)
                .map_err(said)?;
            // The hook is a process of its own and reads the settings file
            // each time, so this takes effect at the next session's end.
            omnimem_settings::set_file_setting(&cx.settings_file, "DAYDREAM", "hooks")?;
            Ok("on".to_owned())
        }
        Action::Keep(yes) => {
            let outcome = if yes {
                daydream::refuse_in_flatpak()
                    .and_then(|()| {
                        daydream::claude_settings_path()
                            .context("no home folder to find Claude Code's settings in")
                    })
                    .and_then(|path| daydream::raise_claude_keeps_days(&path, model::KEEP_DAYS))
                    .map(|_| "kept for a year".to_owned())
                    .map_err(|e| format!("{e:#}"))
            } else {
                Ok("left as it is".to_owned())
            };
            // Asked and answered, whichever way: a failed write is said
            // once in the menu and not offered again and again.
            engine
                .store()
                .string_set(RETENTION_ASKED, "1", None)
                .map_err(|e| e.to_string())?;
            outcome
        }
    }
}

/// Put the client's hook in place. Only Cursor's is this app's to add: it
/// does nothing but report a session ending.
fn add_hook(cx: &Context, source: Source) -> Result<()> {
    match source {
        Source::Cursor => {
            let base = cx
                .hook_base
                .as_deref()
                .context("this program wasn't found")?;
            let path = cursor::hooks_path(None).context("no home folder to find Cursor's in")?;
            cursor::write_hooks(&path, base).map(|_| ())
        }
        _ => anyhow::bail!("OmniMem doesn't add that client's hooks from here"),
    }
}

/// One client's submenu.
struct ClientMenu {
    source: Source,
    submenu: Submenu,
    read_now: MenuItem,
    after: CheckMenuItem,
    /// Whether `after` is in the submenu now.
    after_shown: bool,
    busy: bool,
    last: Option<Result<String, String>>,
}

/// The Session logs submenu and what it is showing.
pub struct LogsMenu {
    pub submenu: Submenu,
    daydream_now: MenuItem,
    separator: PredefinedMenuItem,
    clients: Vec<ClientMenu>,
    /// The clients with a submenu in the menu now, in order.
    shown: Vec<Source>,
    keep_yes: MenuItem,
    keep_no: MenuItem,
    keep_shown: bool,
    /// `None` until the services are running and have been asked.
    status: Option<LogsStatus>,
    busy: bool,
    last: Option<Result<String, String>>,
    in_flatpak: bool,
}

/// The clients a submenu is made for: the ones an adapter reads. Hermes
/// Agent is left out on purpose (Ric's decision, 4 December 2026): it is set
/// up from the command line only, and its sessions are read by `omnimem
/// logs`, the panel's Session logs page and its own hook, not from the tray.
const SOURCES: [Source; 8] = [
    Source::ClaudeCode,
    Source::Codex,
    Source::Copilot,
    Source::Cursor,
    Source::Kiro,
    Source::Vibe,
    Source::OpenCode,
    Source::OpenDesign,
];

impl LogsMenu {
    pub fn new(in_flatpak: bool) -> Result<Self> {
        let (text, enabled) = model::daydream_now_item(None, false, None);
        let this = Self {
            submenu: Submenu::new("Session logs", true),
            daydream_now: MenuItem::new(text, enabled, None),
            separator: PredefinedMenuItem::separator(),
            clients: SOURCES
                .into_iter()
                .map(|source| ClientMenu {
                    source,
                    submenu: Submenu::new(source.label(), true),
                    read_now: MenuItem::new(model::read_now_item(false, None).0, true, None),
                    after: CheckMenuItem::new("Read after each session", true, false, None),
                    after_shown: false,
                    busy: false,
                    last: None,
                })
                .collect(),
            shown: Vec::new(),
            keep_yes: MenuItem::new("", true, None),
            keep_no: MenuItem::new("", true, None),
            keep_shown: false,
            status: None,
            busy: false,
            last: None,
            in_flatpak,
        };
        this.submenu
            .append(&this.daydream_now)
            .context("building the Session logs menu")?;
        for client in &this.clients {
            client
                .submenu
                .append(&client.read_now)
                .context("building a client's Session logs menu")?;
        }
        Ok(this)
    }

    pub fn status(&self) -> Option<&LogsStatus> {
        self.status.as_ref()
    }

    /// Show a fresh reading of where everything stands.
    pub fn set_status(&mut self, status: LogsStatus) {
        self.status = Some(status);
        self.render();
    }

    /// Which action an item's id is for, if it is one of these.
    pub fn action(&self, id: &MenuId) -> Option<Action> {
        if id == self.daydream_now.id() {
            return Some(Action::DaydreamNow);
        }
        if id == self.keep_yes.id() {
            return Some(Action::Keep(true));
        }
        if id == self.keep_no.id() {
            return Some(Action::Keep(false));
        }
        self.clients.iter().find_map(|client| {
            if id == client.read_now.id() {
                Some(Action::ReadNow(client.source))
            } else if id == client.after.id() {
                Some(Action::AfterSessions(client.source))
            } else {
                None
            }
        })
    }

    /// Whether the work an action starts is already under way.
    pub fn is_busy(&self, action: Action) -> bool {
        match action {
            Action::DaydreamNow | Action::Keep(_) => self.busy,
            Action::ReadNow(source) | Action::AfterSessions(source) => self
                .clients
                .iter()
                .any(|client| client.source == source && client.busy),
        }
    }

    pub fn started(&mut self, action: Action) {
        self.mark(action, true, None);
    }

    pub fn finished(&mut self, action: Action, result: Result<String, String>) {
        self.mark(action, false, Some(result));
    }

    fn mark(&mut self, action: Action, busy: bool, result: Option<Result<String, String>>) {
        match action {
            Action::DaydreamNow => {
                self.busy = busy;
                if result.is_some() {
                    self.last = result;
                }
            }
            // The answer shows in what the menu offers next; only a failure
            // needs saying, and Daydream now's line is where there is room.
            Action::Keep(_) => {
                self.busy = busy;
                if let Some(Err(problem)) = result {
                    self.last = Some(Err(problem));
                }
            }
            Action::ReadNow(source) | Action::AfterSessions(source) => {
                if let Some(client) = self.clients.iter_mut().find(|c| c.source == source) {
                    client.busy = busy;
                    match (action, result) {
                        (Action::ReadNow(_), Some(result)) => client.last = Some(result),
                        (_, Some(Err(problem))) => client.last = Some(Err(problem)),
                        _ => {}
                    }
                }
            }
        }
        self.render();
    }

    /// Make the menu say what the state says. Menus have no hidden items, so
    /// one that doesn't belong is taken out and put back when it does.
    fn render(&mut self) {
        let (text, enabled) =
            model::daydream_now_item(self.status.as_ref(), self.busy, self.last.as_ref());
        self.daydream_now.set_text(text);
        self.daydream_now.set_enabled(enabled);
        let none = LogsStatus::default();
        let status = self.status.as_ref().unwrap_or(&none);

        let want = model::log_clients_shown(status);
        if want != self.shown {
            // An item that isn't there is an error, and nothing to undo.
            let _ = self.submenu.remove(&self.separator);
            for client in &self.clients {
                let _ = self.submenu.remove(&client.submenu);
            }
            if !want.is_empty() {
                let _ = self.submenu.append(&self.separator);
            }
            for source in &want {
                if let Some(client) = self.clients.iter().find(|c| c.source == *source) {
                    let _ = self.submenu.append(&client.submenu);
                }
            }
            self.shown = want;
        }

        let mut offer = None;
        for client in &mut self.clients {
            let (text, enabled) = model::read_now_item(client.busy, client.last.as_ref());
            client.read_now.set_text(text);
            client.read_now.set_enabled(enabled);
            let state = status.clients.iter().find(|c| c.source == client.source);
            let after =
                state.and_then(|c| model::after_sessions_item(c, status.hooks_mode, client.busy));
            match after {
                Some((text, enabled, checked)) => {
                    client.after.set_text(text);
                    client.after.set_enabled(enabled);
                    // A click ticks the item itself; this puts it back to
                    // what is true.
                    client.after.set_checked(checked);
                    if !client.after_shown {
                        client.after_shown = client.submenu.insert(&client.after, 1).is_ok();
                    }
                }
                None if client.after_shown => {
                    let _ = client.submenu.remove(&client.after);
                    client.after_shown = false;
                }
                None => {}
            }
            if let Some(found) =
                state.and_then(|c| model::retention_offer(c, status, self.in_flatpak))
            {
                offer = Some((client.source, found));
            }
        }

        // The retention offer, at the end of Claude Code's submenu.
        let claude = self.clients.iter().find(|c| c.source == Source::ClaudeCode);
        match (offer, claude) {
            (Some((_, (yes, no))), Some(claude)) => {
                self.keep_yes.set_text(yes);
                self.keep_no.set_text(no);
                self.keep_yes.set_enabled(!self.busy);
                self.keep_no.set_enabled(!self.busy);
                if !self.keep_shown {
                    self.keep_shown = claude.submenu.append(&self.keep_yes).is_ok()
                        && claude.submenu.append(&self.keep_no).is_ok();
                }
            }
            (None, Some(claude)) if self.keep_shown => {
                let _ = claude.submenu.remove(&self.keep_yes);
                let _ = claude.submenu.remove(&self.keep_no);
                self.keep_shown = false;
            }
            _ => {}
        }
    }

    /// The smoke test's check of this menu: a made-up machine with Claude
    /// Code (hook in place, reading as sessions end, keeping 30 days) and
    /// Codex installed and Cursor not, through the real menu items. Says
    /// what it found, or what was wrong.
    pub fn smoke(&mut self) -> Result<String, String> {
        let client = |source, installed, hook| LogClient {
            source,
            installed,
            hook,
            after_sessions: true,
            keeps_days: (source == Source::ClaudeCode).then_some(30),
        };
        self.set_status(LogsStatus {
            off: false,
            hooks_mode: true,
            clients: vec![
                client(Source::ClaudeCode, true, EndHook::Ready),
                client(Source::Codex, true, EndHook::None),
                client(Source::Cursor, false, EndHook::Addable),
            ],
            retention_asked: false,
        });
        let texts = |menu: &Submenu| -> Vec<String> {
            menu.items()
                .iter()
                .map(|item| {
                    item.as_menuitem()
                        .map(MenuItem::text)
                        .or_else(|| item.as_check_menuitem().map(CheckMenuItem::text))
                        .or_else(|| item.as_submenu().map(Submenu::text))
                        .unwrap_or_else(|| "-".to_owned())
                })
                .collect()
        };
        let top = texts(&self.submenu);
        if top != ["Daydream now", "-", "Claude Code", "Codex"] {
            return Err(format!("the Session logs menu holds {top:?}"));
        }
        let menu_of = |menu: &Self, source| {
            menu.clients
                .iter()
                .find(|c| c.source == source)
                .map(|c| texts(&c.submenu))
                .unwrap_or_default()
        };
        let claude = menu_of(self, Source::ClaudeCode);
        // The offer to keep sessions longer is never made inside the
        // Flatpak, which can only read Claude Code's folder.
        let offer: &[&str] = if self.in_flatpak {
            &[]
        } else {
            &[
                "Keep Claude Code's sessions for a year",
                "Leave it at 30 days",
            ]
        };
        let as_expected = claude.len() == 2 + offer.len()
            && claude[0] == "Read now"
            && claude[1] == "Read after each session"
            && claude[2..]
                .iter()
                .zip(offer)
                .all(|(item, start)| item.starts_with(start));
        if !as_expected {
            return Err(format!("Claude Code's menu holds {claude:?}"));
        }
        let ticked = self
            .clients
            .iter()
            .find(|c| c.source == Source::ClaudeCode)
            .is_some_and(|c| c.after.is_checked());
        if !ticked {
            return Err("Read after each session isn't ticked while it is on".to_owned());
        }
        let codex = menu_of(self, Source::Codex);
        if codex != ["Read now"] {
            return Err(format!("Codex's menu holds {codex:?}"));
        }
        let read = self.clients[0].read_now.id().clone();
        if self.action(&read) != Some(Action::ReadNow(Source::ClaudeCode)) {
            return Err("Read now isn't wired to its client".to_owned());
        }

        // A read under way, then done; and daydream switched off empties it.
        self.started(Action::ReadNow(Source::ClaudeCode));
        let reading = menu_of(self, Source::ClaudeCode);
        self.finished(
            Action::ReadNow(Source::ClaudeCode),
            Ok(model::import_summary(2, 0, 0)),
        );
        let read = menu_of(self, Source::ClaudeCode);
        if reading[0] != "Reading…" || read[0] != "Read now (2 new sessions)" {
            return Err(format!(
                "a read showed as {:?} then {:?}",
                reading[0], read[0]
            ));
        }
        self.set_status(LogsStatus {
            off: true,
            ..LogsStatus::default()
        });
        let off = texts(&self.submenu);
        if off != ["Session logs are switched off in Settings"] {
            return Err(format!("with daydream off the menu holds {off:?}"));
        }
        // Back to how the app starts.
        self.status = None;
        self.last = None;
        for client in &mut self.clients {
            client.last = None;
        }
        self.render();
        Ok("Session logs menu for two clients".to_owned())
    }
}
