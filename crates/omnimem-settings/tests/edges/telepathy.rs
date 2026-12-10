//! `/cloud/telepathy` against a stand-in for the app: what the page shows
//! before joining and after, that a code typed in never comes back in a
//! redirect, and that a code the page shows (a new recovery code, a pairing
//! code) is only ever on the page that answers the click.

use std::sync::{Arc, Mutex};

use omnimem_settings::{
    CloudBackupRow, CloudBackups, CloudBackupsStatus, CloudRestored, Telepathy, TelepathyHeard,
    TelepathyJoined, TelepathyJoinedNow, TelepathyMachine, TelepathyPairing, TelepathyStatus,
    TelepathySynced,
};

use crate::support::{get, panel, post, text};

// Made up: the shape of a recovery code and of a pairing code, nothing more.
const NEW_CODE: &str = "0000-1111-2222-3333-4444-5555-6666-7777-8888-9999-AAAA-BBBB-CCCC-DDDD";
const WRONG_CODE: &str = "ZZZZ-YYYY-XXXX-WWWW";
const PAIR_CODE: &str = "427-K7MQ-2XWD";

#[derive(Default)]
struct Stand {
    hosted: bool,
    joined: Mutex<bool>,
    stopped: Option<String>,
    nobody_fetches: bool,
    left: Mutex<usize>,
    /// Why a sync asked for can't be done, if it can't.
    sync_problem: Option<String>,
    synced: Mutex<Option<TelepathySynced>>,
}

impl Telepathy for Stand {
    fn status(&self) -> Result<TelepathyStatus, String> {
        let joined = *self.joined.lock().unwrap();
        let machine = |label: &str, id: &str, this: bool| TelepathyMachine {
            label: label.into(),
            instance_id: id.into(),
            this_machine: this,
            pushed_at: Some(1_796_000_000),
            pulled_at: if this { Some(1_796_000_100) } else { None },
        };
        Ok(TelepathyStatus {
            enrolled: true,
            hosted: self.hosted,
            has_key: false,
            joined: joined.then(|| TelepathyJoined {
                instance_id: "inst_laptop".into(),
                joined_at: 1_795_900_000,
                key_id: "0123456789abcdef".into(),
                sync_key_only: self.hosted,
                outbox: 3,
                applied: 41,
                position: 40,
            }),
            heard: joined.then(|| TelepathyHeard {
                on: true,
                group_id: Some("grp_home".into()),
                head: 42,
                floor: 30,
                snapshot: Some(30),
                machines: vec![
                    machine("the laptop", "inst_laptop", true),
                    machine("the desktop", "inst_desktop", false),
                ],
                stopped: self.stopped.clone(),
                at: 1_796_000_100,
            }),
            fetching: "the desktop fetches the group's feeds.".into(),
            nobody_fetches: self.nobody_fetches,
            fetches_here: false,
            pairing: None,
            last_sync: self.synced.lock().unwrap().clone(),
        })
    }

    fn sync_now(&self) -> Result<TelepathySynced, String> {
        if !*self.joined.lock().unwrap() {
            return Err("this machine hasn't joined telepathy".into());
        }
        let done = match &self.sync_problem {
            Some(problem) => TelepathySynced {
                said: format!("Telepathy couldn't sync: {problem}."),
                at: 1_796_000_200,
                sent: 0,
                read: 0,
                problem: Some(problem.clone()),
            },
            None => TelepathySynced {
                said: "Synced. Sent 3 changes and read 1204 from your other machines.".into(),
                at: 1_796_000_200,
                sent: 3,
                read: 1204,
                problem: None,
            },
        };
        *self.synced.lock().unwrap() = Some(done.clone());
        Ok(done)
    }

    fn join(&self, code: Option<&str>, _sync: bool) -> Result<TelepathyJoinedNow, String> {
        if code.is_some_and(|c| c == WRONG_CODE) {
            return Err("That isn't a recovery code OmniMem can read.".into());
        }
        *self.joined.lock().unwrap() = true;
        Ok(TelepathyJoinedNow {
            instance_id: "inst_laptop".into(),
            queued: 12,
            recovery_code: code.is_none().then(|| NEW_CODE.to_owned()),
            said: "Joined telepathy. 12 memories are queued.".into(),
        })
    }

    fn join_by_pairing(&self, code: &str, sync: bool) -> Result<TelepathyJoinedNow, String> {
        if code != PAIR_CODE {
            return Err(
                "The other machine says that code is wrong (2 tries left on it). Check it and try again."
                    .into(),
            );
        }
        *self.joined.lock().unwrap() = true;
        Ok(TelepathyJoinedNow {
            instance_id: "inst_laptop".into(),
            queued: 0,
            recovery_code: None,
            said: format!(
                "Joined telepathy{}.",
                if sync { ", sync key only" } else { "" }
            ),
        })
    }

    fn pair(&self, sync_key_only: bool) -> Result<TelepathyPairing, String> {
        Ok(TelepathyPairing {
            code: PAIR_CODE.into(),
            expires_at: 1_796_000_600,
            sync_key_only,
        })
    }

    fn leave(&self) -> Result<bool, String> {
        *self.left.lock().unwrap() += 1;
        let was = std::mem::replace(&mut *self.joined.lock().unwrap(), false);
        Ok(was)
    }
}

/// Enrolled, so the menu has its Cloud section.
struct Enrolled;

impl CloudBackups for Enrolled {
    fn status(&self) -> Result<CloudBackupsStatus, String> {
        Ok(CloudBackupsStatus {
            enrolled: true,
            key_ready: true,
        })
    }
    fn make_key(&self, _: Option<&str>) -> Result<String, String> {
        Err("not here".into())
    }
    fn recovery_code(&self) -> Result<String, String> {
        Err("not here".into())
    }
    fn list(&self) -> Result<Vec<CloudBackupRow>, String> {
        Ok(Vec::new())
    }
    fn back_up(&self) -> Result<String, String> {
        Err("not here".into())
    }
    fn restore(&self, _: &str) -> Result<CloudRestored, String> {
        Err("not here".into())
    }
    fn download(&self, _: &str) -> Result<Vec<u8>, String> {
        Err("not here".into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Err("not here".into())
    }
}

fn with(stand: Stand) -> (omnimem_settings::Panel, Arc<Stand>) {
    let (panel, _engine) = panel();
    let stand = Arc::new(stand);
    panel.set_telepathy(stand.clone());
    panel.set_cloud_backups(Arc::new(Enrolled));
    (panel, stand)
}

fn location(response: &axum::http::Response<Vec<u8>>) -> String {
    response.headers()["location"].to_str().unwrap().to_owned()
}

fn no_store(response: &axum::http::Response<Vec<u8>>) -> bool {
    response
        .headers()
        .get("cache-control")
        .is_some_and(|v| v == "no-store")
}

/// Without telepathy from the app there is no page; with it, it is in the
/// Cloud section of the menu beside Cloud backups and Tunnel.
#[tokio::test]
async fn the_page_is_in_the_cloud_section_beside_backups_and_the_tunnel() {
    let (bare, _engine) = panel();
    assert_eq!(get(&bare, "/cloud/telepathy").await.status(), 404);

    let (panel, _) = with(Stand::default());
    let page = text(&get(&panel, "/").await);
    let backups = page.find(r#"href="/admin/cloud/backups""#).unwrap();
    let telepathy = page.find(r#"href="/admin/cloud/telepathy""#).unwrap();
    let tunnel = page.find(r#"href="/admin/tunnel""#).unwrap();
    assert!(backups < telepathy && telepathy < tunnel, "{page}");
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(page.contains(r#"aria-current="page"><span class="nav-label">Telepathy"#));
    assert!(
        page.contains("What OmniMem Cloud can and can't see"),
        "{page}"
    );
    assert!(page.contains("What any memory says"), "{page}");
}

/// Before joining: the two ways in, and on a hosted instance only the sync
/// key is ticked for both.
#[tokio::test]
async fn before_joining_the_page_offers_pairing_and_the_recovery_code() {
    let (panel, _) = with(Stand::default());
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(page.contains("This machine hasn't joined"), "{page}");
    assert!(page.contains(r#"action="/admin/cloud/telepathy/join-pair""#));
    assert!(page.contains(r#"action="/admin/cloud/telepathy/join""#));
    assert!(
        !page.contains(" checked"),
        "nothing ticked on a machine of your own"
    );

    let (hosted, _) = with(Stand {
        hosted: true,
        ..Stand::default()
    });
    let page = text(&get(&hosted, "/cloud/telepathy").await);
    assert_eq!(
        page.matches(r#"name="sync_key_only" value="1" checked"#)
            .count(),
        2
    );
    assert!(page.contains("somebody else runs the machine"), "{page}");
}

/// Joined: where it stands, the machines and when each was last heard
/// from, why it stopped, and a group nobody fetches feeds for.
#[tokio::test]
async fn joined_the_page_says_where_it_stands() {
    let (panel, _) = with(Stand {
        joined: Mutex::new(true),
        stopped: Some("a batch from the desktop is in format 9, which this version doesn't read: update OmniMem to keep in sync".into()),
        nobody_fetches: true,
        ..Stand::default()
    });
    let page = text(&get(&panel, "/cloud/telepathy").await);
    for expected in [
        "grp_home",
        "the laptop",
        "the desktop",
        "this one",
        "update OmniMem to keep in sync",
        "No machine in this group fetches feeds",
        "TELEPATHY_FEEDS=true",
        r#"action="/admin/cloud/telepathy/pair""#,
        r#"action="/admin/cloud/telepathy/leave""#,
        "every memory here stays",
    ] {
        assert!(page.contains(expected), "{expected}: {page}");
    }
    assert!(page.contains("<dd>40 ") && page.contains("of 42"), "{page}");
    assert!(!page.contains(r#"action="/admin/cloud/telepathy/join""#));

    let (fine, _) = with(Stand {
        joined: Mutex::new(true),
        ..Stand::default()
    });
    let page = text(&get(&fine, "/cloud/telepathy").await);
    assert!(page.contains("the desktop fetches the group"), "{page}");
    assert!(!page.contains("No machine in this group fetches feeds"));
}

/// The first machine's join makes the key: its recovery code is on the page
/// that answers, not cached, and on no other page.
#[tokio::test]
async fn a_new_recovery_code_is_shown_once() {
    let (panel, _) = with(Stand::default());
    let answer = post(&panel, "/cloud/telepathy/join", "code=").await;
    assert_eq!(answer.status(), 200);
    assert!(no_store(&answer));
    let page = text(&answer);
    assert!(page.contains(NEW_CODE), "{page}");
    assert!(page.contains("Joined telepathy"), "{page}");
    let again = text(&get(&panel, "/cloud/telepathy").await);
    assert!(!again.contains(NEW_CODE));
}

/// A wrong recovery code, or a wrong pairing code, is answered with a
/// redirect whose words don't repeat it.
#[tokio::test]
async fn a_wrong_code_is_refused_and_never_repeated() {
    let (panel, stand) = with(Stand::default());
    let answer = post(
        &panel,
        "/cloud/telepathy/join",
        &format!("code={WRONG_CODE}&sync_key_only=1"),
    )
    .await;
    assert_eq!(answer.status(), 303);
    let to = location(&answer);
    assert!(to.starts_with("/admin/cloud/telepathy?error="), "{to}");
    assert!(to.contains("recovery%20code"), "{to}");
    for part in WRONG_CODE.split('-') {
        assert!(!to.contains(part), "{to}");
    }
    assert!(!*stand.joined.lock().unwrap());

    let answer = post(
        &panel,
        "/cloud/telepathy/join-pair",
        "pairing_code=123-AAAA-BBBB",
    )
    .await;
    let to = location(&answer);
    assert!(to.contains("tries%20left"), "{to}");
    assert!(!to.contains("AAAA") && !to.contains("123"), "{to}");

    // An empty one says what to do.
    let answer = post(&panel, "/cloud/telepathy/join-pair", "pairing_code=").await;
    assert!(location(&answer).contains("error="));

    // The right one joins, and says so in the redirect.
    let answer = post(
        &panel,
        "/cloud/telepathy/join-pair",
        &format!("pairing_code={PAIR_CODE}&sync_key_only=1"),
    )
    .await;
    let to = location(&answer);
    assert!(
        to.contains("message=") && to.contains("sync%20key%20only"),
        "{to}"
    );
    assert!(!to.contains("K7MQ"), "{to}");
    assert!(*stand.joined.lock().unwrap());
}

/// A pairing code is on the page that answers the click, not cached, and
/// gone from the page after.
#[tokio::test]
async fn a_pairing_code_is_shown_once() {
    let (panel, _) = with(Stand {
        joined: Mutex::new(true),
        ..Stand::default()
    });
    let answer = post(&panel, "/cloud/telepathy/pair", "sync_key_only=1").await;
    assert_eq!(answer.status(), 200);
    assert!(no_store(&answer));
    let page = text(&answer);
    assert!(page.contains(PAIR_CODE), "{page}");
    assert!(page.contains("only the key telepathy uses"), "{page}");
    assert!(!text(&get(&panel, "/cloud/telepathy").await).contains(PAIR_CODE));
}

/// Leaving says every memory stays.
#[tokio::test]
async fn leaving_keeps_every_memory() {
    let (panel, stand) = with(Stand {
        joined: Mutex::new(true),
        ..Stand::default()
    });
    let answer = post(&panel, "/cloud/telepathy/leave", "").await;
    let to = location(&answer);
    assert!(to.contains("every%20memory%20here%20stays"), "{to}");
    assert_eq!(*stand.left.lock().unwrap(), 1);
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(page.contains("This machine hasn't joined"));
}

/// Sync now is a button on a joined machine's page only. It says how many
/// changes went each way in the answer, and the page keeps showing how the
/// last one went.
#[tokio::test]
async fn sync_now_says_what_was_sent_and_read() {
    let form = r#"action="/admin/cloud/telepathy/sync""#;
    let (unjoined, _) = with(Stand::default());
    let page = text(&get(&unjoined, "/cloud/telepathy").await);
    assert!(!page.contains(form) && !page.contains("Sync now"), "{page}");
    let answer = post(&unjoined, "/cloud/telepathy/sync", "").await;
    assert!(
        location(&answer).contains("error="),
        "{}",
        location(&answer)
    );

    let (panel, stand) = with(Stand {
        joined: Mutex::new(true),
        ..Stand::default()
    });
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(page.contains(form), "{page}");
    assert!(page.contains(">Sync now</button>"), "{page}");
    assert!(page.contains("not asked for yet"), "{page}");

    let answer = post(&panel, "/cloud/telepathy/sync", "").await;
    assert_eq!(answer.status(), 303);
    let to = location(&answer);
    assert!(
        to.starts_with("/admin/cloud/telepathy?message=Synced.%20Sent%203%20changes"),
        "{to}"
    );
    assert!(stand.synced.lock().unwrap().is_some());
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(page.contains("sent 3, read 1,204"), "{page}");
    assert!(!page.contains("not asked for yet"), "{page}");
}

/// A sync that couldn't is an error on the page, in the words the app gave,
/// and stays on it as how the last one went.
#[tokio::test]
async fn a_sync_that_couldnt_says_why() {
    let (panel, _) = with(Stand {
        joined: Mutex::new(true),
        sync_problem: Some("telepathy is off for this group in OmniMem Cloud".into()),
        ..Stand::default()
    });
    let answer = post(&panel, "/cloud/telepathy/sync", "").await;
    let to = location(&answer);
    assert!(
        to.starts_with("/admin/cloud/telepathy?error=Telepathy%20couldn%27t%20sync"),
        "{to}"
    );
    let page = text(&get(&panel, "/cloud/telepathy").await);
    assert!(
        page.contains(
            r#"<span class="indicator err">Couldn't</span> telepathy is off for this group"#
        ) || page.contains("Couldn&#x27;t</span> telepathy is off for this group"),
        "{page}"
    );
}
