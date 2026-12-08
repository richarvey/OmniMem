//! Telepathy's reading list (phase 4): `feeds.yml` travels, and one machine
//! fetches it for the group.
//!
//! - **The list** is a set of feeds keyed by URL. Each feed's settings are
//!   one value, the latest change winning, and a feed taken off is kept as a
//!   removal with its clock, so it doesn't come back from a machine that
//!   hadn't heard. `feeds.yml` stays the source of truth on each machine:
//!   before a push the file is read and whatever differs from what it held
//!   when last read or written is recorded as a change here ([`note`]), and
//!   after a pull that brought anything the file is written from what the
//!   group holds ([`write`]), keeping its order and any feed this version
//!   doesn't send. What the file last held is kept in kv, beside the pull
//!   position, so a feed that arrived and isn't in the file yet isn't
//!   taken for one somebody removed here.
//! - **Fetching**: only a machine with `TELEPATHY_FEEDS=true` runs the RSS
//!   scheduler while it is in a group with telepathy on, so the articles are
//!   fetched once and travel as knowledge memories. Each machine says
//!   whether it fetches, as a record of its own, so every machine can tell
//!   when none does ([`fetching`]). A machine that hasn't joined fetches as
//!   it always has, whatever the setting says.
//!
//! Settings never travel: `TELEPATHY_FEEDS` is each machine's own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, anyhow};
use omnimem_engine::feeds_file::{self, Feed};
use omnimem_store::Store;
use serde_json::Value;

/// `TELEPATHY_FEEDS`: this machine fetches the reading list for its group.
pub fn fetches() -> bool {
    omnimem_core::flag::TELEPATHY_FEEDS.get()
}

/// A feed's URL as the list keys it.
fn url_of(feed: &Feed) -> String {
    feeds_file::scalar(feed.get("url").unwrap_or(&Value::Null))
        .trim()
        .to_owned()
}

/// The feeds of a reading list that travel, by URL, each as the list keeps
/// it once checked. A feed that fails the checks an uploaded one gets stays
/// on this machine, untouched.
fn travelling(feeds: &[Feed]) -> BTreeMap<String, Value> {
    feeds
        .iter()
        .filter_map(|feed| feeds_file::validate_feed(feed).ok())
        .map(|feed| (url_of(&feed), Value::Object(feed)))
        .filter(|(url, _)| omnimem_store::is_feed_url(url))
        .collect()
}

/// Where what `feeds.yml` held when it was last read or written is kept:
/// each travelling feed's URL and its settings, as canonical JSON.
pub(super) const SEEN_KEY: &str = "meta:telepathy:feeds-seen";

fn seen(store: &Store) -> BTreeMap<String, String> {
    store
        .string_get(SEEN_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn keep_seen(store: &Store, feeds: &BTreeMap<String, Value>) -> Result<()> {
    let seen: BTreeMap<&String, String> = feeds
        .iter()
        .map(|(url, feed)| (url, omnimem_store::telepathy_merge::canonical(feed)))
        .collect();
    store.string_set(SEEN_KEY, &serde_json::to_string(&seen)?, None)?;
    Ok(())
}

/// Record what changed in `feeds.yml` since it was last read or written, for
/// the other machines: a feed added or edited, and one taken off. Nothing
/// before joining. Says how many feeds changed.
pub fn note(store: &Store, path: &Path) -> Result<usize> {
    if store.telepathy_origin()?.is_none() {
        return Ok(0);
    }
    let now = travelling(&feeds_file::load(path).map_err(|e| anyhow!(e))?);
    let before = seen(store);
    let changed: BTreeMap<String, Value> = now
        .iter()
        .filter(|(url, feed)| {
            before.get(*url).map(String::as_str)
                != Some(omnimem_store::telepathy_merge::canonical(feed).as_str())
        })
        .map(|(url, feed)| (url.clone(), feed.clone()))
        .collect();
    let removed: Vec<String> = before
        .keys()
        .filter(|url| !now.contains_key(*url))
        .cloned()
        .collect();
    let noted = store.telepathy_note_feeds(&changed, &removed)?;
    keep_seen(store, &now)?;
    Ok(noted)
}

/// Write `feeds.yml` from what the group holds, if it says anything else:
/// a feed changed elsewhere takes its new settings in its place, one taken
/// off goes, one added elsewhere goes on the end. A feed this machine never
/// sends (one that fails the checks) stays where it is. What is in the file
/// now is recorded first, so an edit made a moment ago isn't overwritten.
/// Says whether the file changed.
pub fn write(store: &Store, path: &Path) -> Result<bool> {
    note(store, path)?;
    let group = store.telepathy_feeds()?;
    let current = feeds_file::load(path).map_err(|e| anyhow!(e))?;
    let mut seen = BTreeSet::new();
    let mut next: Vec<Feed> = Vec::with_capacity(current.len());
    for raw in &current {
        let Ok(checked) = feeds_file::validate_feed(raw) else {
            next.push(raw.clone());
            continue;
        };
        let url = url_of(&checked);
        if !omnimem_store::is_feed_url(&url) {
            next.push(raw.clone());
            continue;
        }
        if !seen.insert(url.clone()) {
            // The same URL twice: the group holds one.
            continue;
        }
        match group.get(&url).and_then(Value::as_object) {
            None => {}
            Some(theirs) if *theirs == checked => next.push(raw.clone()),
            Some(theirs) => next.push(in_order(theirs)),
        }
    }
    for (url, feed) in &group {
        if !seen.contains(url)
            && let Some(feed) = feed.as_object()
        {
            next.push(in_order(feed));
        }
    }
    if next == current {
        return Ok(false);
    }
    feeds_file::save(path, &next).map_err(|e| anyhow!(e))?;
    keep_seen(store, &travelling(&next))?;
    Ok(true)
}

/// A feed with its keys in the order the reading list writes them (it
/// travels with them sorted).
fn in_order(feed: &Feed) -> Feed {
    feeds_file::validate_feed(feed).unwrap_or_else(|_| feed.clone())
}

/// A feed another machine sent, checked as an uploaded one is: it has to
/// come through the checks unchanged, or it says something this version
/// doesn't keep, which stops the pull rather than lose it.
pub fn check(feed: &Value) -> std::result::Result<(), String> {
    let map = feed.as_object().ok_or("a feed isn't a mapping")?;
    let checked = feeds_file::validate_feed(map)?;
    let same = omnimem_store::telepathy_merge::canonical(&Value::Object(checked))
        == omnimem_store::telepathy_merge::canonical(feed);
    if same {
        Ok(())
    } else {
        Err("a feed with settings this version doesn't keep".to_owned())
    }
}

/// Whether the RSS scheduler fetches on this machine. A machine that isn't
/// enrolled and joined fetches as it always has; one that is leaves it to
/// the machine with `TELEPATHY_FEEDS=true`, unless the relay last said its
/// group has telepathy off (or it is in no group).
pub fn may_fetch(data_dir: &Path, store: &Store) -> bool {
    if fetches() {
        return true;
    }
    let joined = matches!(super::joined(data_dir), Ok(Some(_)))
        && matches!(crate::cloud::enrolment(data_dir), Ok(Some(_)));
    may_fetch_with(false, joined, super::status(store).as_ref())
}

/// [`may_fetch`] from what it reads: `TELEPATHY_FEEDS`, whether this
/// machine is enrolled and joined, and the relay's last word. Joined, it
/// leaves fetching to the group until the relay has said the group is off
/// or that it is in none.
pub fn may_fetch_with(fetches: bool, joined: bool, status: Option<&super::Status>) -> bool {
    fetches || !joined || status.is_some_and(|s| !s.on || s.group_id.is_none())
}

/// Who fetches the group's reading list, as this machine knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetching {
    /// This machine does (`TELEPATHY_FEEDS=true`).
    pub here: bool,
    /// The other machines in the group that said they do, by label.
    pub others: Vec<String>,
    /// How many feeds the group's reading list holds.
    pub feeds: usize,
}

impl Fetching {
    /// The group has a reading list and no machine in it fetches: nothing
    /// new arrives until one does.
    pub fn nobody(&self) -> bool {
        self.feeds > 0 && !self.here && self.others.is_empty()
    }

    /// In words, for `telepathy status` and the panel.
    pub fn words(&self) -> String {
        let others = self.others.join(", ");
        match (self.here, self.others.is_empty()) {
            _ if self.nobody() => NOBODY.to_owned(),
            (true, true) => "This machine fetches the group's feeds.".to_owned(),
            (true, false) => format!(
                "This machine fetches the group's feeds, and so does {others}: one is enough, so the same article is fetched twice."
            ),
            (false, false) => format!("{others} fetches the group's feeds."),
            (false, true) => "The group's reading list is empty.".to_owned(),
        }
    }
}

/// What status says when nothing fetches.
pub const NOBODY: &str = "No machine in this group fetches feeds, so no new articles arrive: set TELEPATHY_FEEDS=true on the one that should";

/// Who fetches: this machine's setting, and the others' records, counting
/// only machines the relay last listed in the group (a machine that left
/// can't take its record back).
pub fn fetching(store: &Store) -> Fetching {
    let me = store.telepathy_origin().ok().flatten().unwrap_or_default();
    let listed: BTreeSet<String> = super::status(store)
        .map(|s| s.machines.into_iter().map(|m| m.instance_id).collect())
        .unwrap_or_default();
    let labels = store.telepathy_labels().unwrap_or_default();
    let others = store
        .telepathy_fetchers()
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, on)| *on && *id != me && (listed.is_empty() || listed.contains(id)))
        .map(|(id, _)| labels.get(&id).cloned().unwrap_or(id))
        .collect();
    Fetching {
        here: fetches(),
        others,
        feeds: store.telepathy_feeds().map(|f| f.len()).unwrap_or(0),
    }
}
