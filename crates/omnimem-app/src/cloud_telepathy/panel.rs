//! The settings panel's Telepathy page, for an instance whose owner has no
//! shell on it (a hosted one, say): everything `omnimem telepathy` does,
//! behind `omnimem_settings::Telepathy`.
//!
//! Each call runs as the panel (the panel enters [`omnimem_store::Actor`]
//! `Panel` before calling), so joining, pairing and leaving are audited as
//! a person's acts there. A code typed in is never put in an error: one
//! that can't be read is answered in fixed words.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use omnimem_engine::Engine;
use omnimem_settings::{
    Telepathy, TelepathyHeard, TelepathyJoined, TelepathyJoinedNow, TelepathyMachine,
    TelepathyPairing, TelepathyStatus, TelepathySynced,
};
use serde_json::{Map, Value};

use super::{
    CloudRelay, Code, Gift, Held, Holder, Joiner, Paired, SyncKey, check_group_model, feeds, gift,
    group_of, join, joined, keep_gift, leave, position, request_sync, status, sync_key,
    sync_key_path, synced_now,
};
use crate::cloud::{enrolment, now};
use crate::cloud_backup::BackupKey;

/// How long the page waits for the other machine to send its key, and how
/// often it looks: the other machine looks every two seconds too.
const JOIN_WAIT: Duration = Duration::from_secs(90);
const LOOK: Duration = Duration::from_secs(2);

/// What the panel's Telepathy page does, in this app.
pub struct ForPanel {
    engine: Arc<Engine>,
    data_dir: PathBuf,
    /// How the last pairing this machine opened went, in words.
    pairing: Arc<Mutex<Option<String>>>,
}

impl ForPanel {
    pub fn new(engine: Arc<Engine>, data_dir: PathBuf) -> Self {
        Self {
            engine,
            data_dir,
            pairing: Arc::new(Mutex::new(None)),
        }
    }

    fn relay(&self) -> Result<CloudRelay> {
        let enrolment = enrolment(&self.data_dir)?.ok_or_else(|| {
            anyhow!("This OmniMem isn't enrolled with OmniMem Cloud: run `omnimem cloud enrol` on it first.")
        })?;
        Ok(CloudRelay { enrolment })
    }

    fn not_joined_yet(&self) -> Result<()> {
        if let Some(already) = joined(&self.data_dir)? {
            bail!(
                "This machine joined telepathy already, as {}. Leave first to join again.",
                already.instance_id
            );
        }
        Ok(())
    }

    /// Join with the key this machine now holds (or one made from `code`),
    /// once the group's model is checked, and say so.
    fn join_now(&self, code: Option<&str>, said: &str) -> Result<TelepathyJoinedNow> {
        let store = self.engine.store();
        let had_key = sync_key(&self.data_dir)?.is_some();
        let mut unchecked = None;
        let (state, queued) = join(&self.data_dir, store, code, |key| {
            unchecked = check_group_model(&self.data_dir, key)?;
            Ok(())
        })?;
        let recovery_code = (!had_key && code.is_none())
            .then(|| crate::cloud_backup::key(&self.data_dir).ok().flatten())
            .flatten()
            .map(|key| key.code());
        let mut words = format!(
            "{said}Joined telepathy. {queued} memories and suppressed topics are queued for your other machines, and they go within a minute once telepathy is on for this machine's group in the OmniMem Cloud dashboard."
        );
        if let Some(note) = unchecked {
            words.push_str(&format!(" {note}"));
        }
        Ok(TelepathyJoinedNow {
            instance_id: state.instance_id,
            queued,
            recovery_code,
            said: words,
        })
    }
}

/// An error as the page shows it.
fn words<T>(done: Result<T>) -> Result<T, String> {
    done.map_err(|problem| format!("{problem:#}"))
}

/// A sync that was asked for, as the page shows it.
fn for_page(done: super::SyncedNow) -> TelepathySynced {
    TelepathySynced {
        said: done.words(),
        at: done.at,
        sent: done.sent,
        read: done.read,
        problem: done.problem,
    }
}

/// What a recovery code typed in that can't be read is answered with: never
/// the code, nor any part of it.
const NOT_A_CODE: &str = "That isn't a recovery code OmniMem can read. Check it against the one you kept: it is 56 letters and digits, in 14 groups of four.";
const NOT_A_PAIRING_CODE: &str = "That isn't a pairing code. It is three digits and eight letters or digits, such as 427-K7MQ-2XWD, as the other machine shows it.";

impl Telepathy for ForPanel {
    fn status(&self) -> Result<TelepathyStatus, String> {
        words((|| {
            let store = self.engine.store();
            let enrolled = enrolment(&self.data_dir)?;
            let joined = joined(&self.data_dir)?;
            let me = joined.as_ref().map(|j| j.instance_id.clone());
            let heard = status(store)
                .filter(|_| joined.is_some())
                .map(|s| TelepathyHeard {
                    on: s.on,
                    group_id: s.group_id,
                    head: s.head,
                    floor: s.floor,
                    snapshot: s.snapshot,
                    machines: s
                        .machines
                        .into_iter()
                        .map(|m| TelepathyMachine {
                            label: m.label.unwrap_or_else(|| m.instance_id.clone()),
                            this_machine: me.as_deref() == Some(m.instance_id.as_str()),
                            instance_id: m.instance_id,
                            pushed_at: m.pushed_at,
                            pulled_at: m.pulled_at,
                        })
                        .collect(),
                    stopped: s.stopped,
                    at: s.at,
                });
            let local = store.telepathy_state()?;
            let fetching = feeds::fetching(store);
            Ok(TelepathyStatus {
                enrolled: enrolled.is_some(),
                hosted: enrolled.as_ref().is_some_and(|e| e.name.is_some()),
                has_key: sync_key(&self.data_dir)?.is_some(),
                joined: joined.map(|j| TelepathyJoined {
                    instance_id: j.instance_id,
                    joined_at: j.joined_at,
                    key_id: j.key_id,
                    sync_key_only: sync_key_path(&self.data_dir).exists(),
                    outbox: local.as_ref().map_or(0, |l| l.outbox),
                    applied: local.as_ref().map_or(0, |l| l.applied),
                    position: position(store).after,
                }),
                heard,
                fetching: fetching.words(),
                nobody_fetches: fetching.nobody(),
                fetches_here: fetching.here,
                pairing: self.pairing.lock().ok().and_then(|p| p.clone()),
                last_sync: synced_now(store).map(for_page),
            })
        })())
    }

    fn join(&self, code: Option<&str>, sync_key_only: bool) -> Result<TelepathyJoinedNow, String> {
        words((|| {
            self.not_joined_yet()?;
            let given = match code {
                Some(code) => Some(BackupKey::from_code(code).map_err(|_| anyhow!(NOT_A_CODE))?),
                None => None,
            };
            self.relay()?;
            match (given, sync_key_only) {
                (Some(key), true) => {
                    // The code becomes the sync key, and only that is kept:
                    // this machine opens no backup.
                    let sync = SyncKey::from_backup(&key);
                    keep_gift(&self.data_dir, &Gift::SyncKey(sync.bytes()))?;
                    self.join_now(None, "")
                }
                (Some(_), false) => self.join_now(code, ""),
                (None, true) if sync_key_path(&self.data_dir).exists() => self.join_now(None, ""),
                (None, true) => bail!(
                    "To keep only the sync key, give the recovery code: this machine would otherwise join with a backup key, made here or kept already."
                ),
                (None, false) => self.join_now(None, ""),
            }
        })())
    }

    fn join_by_pairing(
        &self,
        pairing_code: &str,
        sync_key_only: bool,
    ) -> Result<TelepathyJoinedNow, String> {
        words((|| {
            self.not_joined_yet()?;
            let code = Code::parse(pairing_code).map_err(|_| anyhow!(NOT_A_PAIRING_CODE))?;
            let relay = self.relay()?;
            let group = group_of(&relay)?;
            let joiner = Joiner::answer(&relay, &group, &relay.enrolment.instance_id, &code)?;
            let until = std::time::Instant::now() + JOIN_WAIT;
            let gift = loop {
                if std::time::Instant::now() >= until {
                    bail!(
                        "The other machine didn't send its key: check it is still showing the code, and try again."
                    );
                }
                std::thread::sleep(LOOK);
                match joiner.step(&relay)? {
                    Paired::Waiting => {}
                    Paired::Refused { tries_left } => bail!(
                        "The other machine says that code is wrong ({tries_left} tries left on it). Check it and try again."
                    ),
                    Paired::Closed => bail!(
                        "That pairing had three wrong codes and is closed. Show a new code on the other machine."
                    ),
                    Paired::Got(gift) => break gift,
                }
            };
            let (kept, said) = match (gift, sync_key_only) {
                (Gift::BackupKey(bytes), true) => (
                    Gift::SyncKey(SyncKey::from_backup(&BackupKey::from_secret(bytes)).bytes()),
                    "The other machine sent its backup key, and this one kept only the sync key from it, so it opens no backup. ",
                ),
                (Gift::BackupKey(bytes), false) => (
                    Gift::BackupKey(bytes),
                    "The other machine sent its backup key: this one's backups open with the same recovery code. ",
                ),
                (Gift::SyncKey(bytes), _) => (
                    Gift::SyncKey(bytes),
                    "The other machine sent the sync key only: this machine syncs, and opens no backup. ",
                ),
            };
            keep_gift(&self.data_dir, &kept)?;
            self.join_now(None, said)
        })())
    }

    fn pair(&self, sync_key_only: bool) -> Result<TelepathyPairing, String> {
        words((|| {
            if joined(&self.data_dir)?.is_none() {
                bail!("Join this machine first: only a machine that has joined can add another.");
            }
            let relay = self.relay()?;
            let gift = gift(&self.data_dir, sync_key_only)?;
            let sync_only = matches!(gift, Gift::SyncKey(_));
            let group = group_of(&relay)?;
            let instance_id = relay.enrolment.instance_id.clone();
            let mut holder = Holder::open(&relay, &group, &instance_id, gift)?;
            let shown = TelepathyPairing {
                code: holder.code.to_string(),
                expires_at: holder.expires_at,
                sync_key_only: sync_only,
            };
            let _ = self.engine.store().telepathy_audit(
                "telepathy_pair",
                Map::from_iter([("sync_key_only".to_owned(), Value::Bool(sync_only))]),
            );
            let outcome = self.pairing.clone();
            let say = move |words: String| {
                if let Ok(mut slot) = outcome.lock() {
                    *slot = Some(words);
                }
            };
            say("A pairing code is open, for ten minutes from when it was shown.".to_owned());
            // The holder's side runs on, so the page needn't stay open.
            std::thread::Builder::new()
                .name("telepathy-pair".into())
                .spawn(move || {
                    loop {
                        if now() >= holder.expires_at {
                            say("The last pairing code ran out without another machine using it.".to_owned());
                            return;
                        }
                        std::thread::sleep(LOOK);
                        match holder.step(&relay) {
                            Ok(Held::Waiting) => {}
                            Ok(Held::Wrong { joiner }) => say(format!(
                                "{joiner} tried a wrong code. The pairing stays open for another try."
                            )),
                            Ok(Held::Closed) => {
                                say("Three wrong codes were tried, so the last pairing closed. Show a new code to try again.".to_owned());
                                return;
                            }
                            Ok(Held::Sent { joiner }) => {
                                say(format!("Sent the key to {joiner}, sealed. It joins as soon as it has opened it."));
                                return;
                            }
                            Err(problem) => {
                                say(format!("The last pairing stopped: {problem:#}"));
                                return;
                            }
                        }
                    }
                })
                .map_err(|e| anyhow!("couldn't wait for the other machine: {e}"))?;
            Ok(shown)
        })())
    }

    fn sync_now(&self) -> Result<TelepathySynced, String> {
        // Asked of the loop, as the command asks: it does all the syncing.
        words(request_sync(&self.data_dir, self.engine.store()).map(for_page))
    }

    fn leave(&self) -> Result<bool, String> {
        words(leave(&self.data_dir, self.engine.store()))
    }
}
