//! Pairing: a machine that has the key gives it to a new machine in the same
//! group, which types a short code instead of the recovery code.
//!
//! The relay is a mailbox between the two. They run SPAKE2 through it with
//! the code as the password, so the relay, which carries every message, can't
//! test a guess at the code offline: each guess costs it a live attempt, and
//! the third wrong one closes the pairing. The joiner proves it knew the code
//! first, and only then does the holder send anything keyed by what they
//! agreed: the key, sealed (`docs/telepathy-spec.md`, "Pairing").
//!
//! ```text
//! code       slot (3 digits) "-" secret (8 Crockford base32, 40 bits), e.g. 427-K7MQ-2XWD
//! SPAKE2     Ed25519, holder = A, joiner = B, identities "omnimem-telepathy-holder" and
//!            "omnimem-telepathy-joiner", password "omnimem-telepathy-pair-v1\n" secret
//!            (the slot only finds the pairing: the relay gives it once the first
//!            message is made, and the transcript binds the pairing anyway)
//! transcript group_id "\n" pairing_id "\n" holder "\n" joiner
//! keys       HKDF-SHA256(salt "omnimem-telepathy-pair-v1", ikm = K, info = label "\n" transcript),
//!            label "confirm" (the joiner's 32-byte proof) and "seal"
//! sealed     nonce (12) || ChaCha20-Poly1305(seal key, nonce, aad = transcript,
//!            {"v": 1, "kind": "backup_key" | "sync_key", "key": "<base64url>"})
//! ```

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::{aead, constant_time, hkdf};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use spake2::{Ed25519Group, Identity, Password, Spake2};

const SALT: &[u8] = b"omnimem-telepathy-pair-v1";
const HOLDER: &[u8] = b"omnimem-telepathy-holder";
const JOINER: &[u8] = b"omnimem-telepathy-joiner";
/// Crockford's base32, as the recovery code is written.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const SECRET_LEN: usize = 8;

/// What a pairing hands over.
#[derive(Clone, PartialEq, Eq)]
pub enum Gift {
    /// The backup key: the new machine is then exactly one joined with the
    /// recovery code, its backups opening with the same code.
    BackupKey([u8; 32]),
    /// Only the sync key: it syncs, and opens no backup.
    SyncKey([u8; 32]),
}

impl std::fmt::Debug for Gift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BackupKey(_) => "Gift::BackupKey",
            Self::SyncKey(_) => "Gift::SyncKey",
        })
    }
}

impl Gift {
    fn to_json(&self) -> Vec<u8> {
        let (kind, key) = match self {
            Self::BackupKey(key) => ("backup_key", key),
            Self::SyncKey(key) => ("sync_key", key),
        };
        serde_json::to_vec(
            &serde_json::json!({"v": 1, "kind": kind, "key": URL_SAFE_NO_PAD.encode(key)}),
        )
        .expect("JSON serialises")
    }

    fn from_json(bytes: &[u8]) -> Result<Self> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).context("what the other machine sent isn't a key")?;
        if value["v"].as_u64() != Some(1) {
            bail!("the other machine runs a newer OmniMem: update this one to pair");
        }
        let key: [u8; 32] = value["key"]
            .as_str()
            .and_then(|k| URL_SAFE_NO_PAD.decode(k).ok())
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| anyhow!("what the other machine sent isn't a key"))?;
        match value["kind"].as_str() {
            Some("backup_key") => Ok(Self::BackupKey(key)),
            Some("sync_key") => Ok(Self::SyncKey(key)),
            _ => bail!("the other machine sent a kind of key this OmniMem doesn't know"),
        }
    }
}

/// A pairing code: the slot the relay gave, and the secret only the two
/// machines (and the person between them) know.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    pub slot: u16,
    secret: String,
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Code({}-…)", self.slot)
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}-{}-{}",
            self.slot,
            &self.secret[..4],
            &self.secret[4..]
        )
    }
}

impl Code {
    fn make(slot: u16) -> Result<Self> {
        let mut bytes = [0u8; SECRET_LEN];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow!("could not make a pairing code"))?;
        let secret = bytes
            .iter()
            .map(|b| ALPHABET[usize::from(b & 31)] as char)
            .collect();
        Ok(Self { slot, secret })
    }

    /// A code however it was typed: any case, with or without hyphens or
    /// spaces, O for 0 and I or L for 1.
    pub fn parse(text: &str) -> Result<Self> {
        let wrong = || {
            anyhow!(
                "a pairing code is three digits and eight letters or digits, such as 427-K7MQ-2XWD"
            )
        };
        let mut chars = text
            .chars()
            .filter(|c| *c != '-' && !c.is_whitespace())
            .map(|c| match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            });
        let slot: String = chars.by_ref().take(3).collect();
        let secret: String = chars.collect();
        let slot: u16 = slot
            .parse()
            .ok()
            .filter(|s| (100..=999).contains(s))
            .ok_or_else(wrong)?;
        if secret.len() != SECRET_LEN || !secret.bytes().all(|b| ALPHABET.contains(&b)) {
            return Err(wrong());
        }
        Ok(Self { slot, secret })
    }

    fn password(&self) -> Password {
        Password::new(format!("omnimem-telepathy-pair-v1\n{}", self.secret))
    }
}

fn transcript(group_id: &str, pairing_id: &str, holder: &str, joiner: &str) -> String {
    format!("{group_id}\n{pairing_id}\n{holder}\n{joiner}")
}

fn derive(k: &[u8], label: &str, transcript: &str) -> [u8; 32] {
    let info = format!("{label}\n{transcript}");
    let mut out = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, SALT)
        .extract(k)
        .expand(&[info.as_bytes()], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF-SHA256 fills 32 bytes");
    out
}

fn aead_key(key: &[u8; 32]) -> aead::LessSafeKey {
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::CHACHA20_POLY1305, key).expect("a 32-byte key"),
    )
}

/// The relay's side of pairing, behind a trait so the tests can play it.
pub trait Mailbox {
    /// Open a pairing with the holder's first message.
    fn pair_open(&self, msg: &str) -> Result<Opened>;
    /// The holder's look at its pairing.
    fn pair_look(&self, pairing_id: &str) -> Result<HolderSees>;
    /// The holder sends the key, sealed.
    fn pair_send(&self, pairing_id: &str, sealed: &str) -> Result<()>;
    /// The holder says the answer was wrong, with a fresh first message.
    /// `Ok(false)` once the pairing has closed.
    fn pair_wrong(&self, pairing_id: &str, msg: &str) -> Result<bool>;
    /// The joiner looks up the slot its code names.
    fn pair_find(&self, slot: u16) -> Result<Found>;
    fn pair_answer(&self, pairing_id: &str, msg: &str, confirm: &str) -> Result<()>;
    /// The joiner's look at the pairing it answered.
    fn pair_wait(&self, pairing_id: &str) -> Result<JoinerSees>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub pairing_id: String,
    pub slot: u16,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderSees {
    Waiting,
    Answered {
        joiner: String,
        msg: String,
        confirm: String,
    },
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub pairing_id: String,
    pub holder: String,
    pub msg: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinerSees {
    Answered,
    Refused { tries_left: u64 },
    Done { sealed: String },
    Closed,
}

/// What a holder's step came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    Waiting,
    /// A wrong code was tried; the pairing is open again.
    Wrong {
        joiner: String,
    },
    /// The key went to this machine.
    Sent {
        joiner: String,
    },
    /// Three wrong codes: closed.
    Closed,
}

/// The machine with the key, with a pairing open.
pub struct Holder {
    pub code: Code,
    pub pairing_id: String,
    pub expires_at: u64,
    group_id: String,
    me: String,
    gift: Gift,
    state: Option<Spake2<Ed25519Group>>,
}

fn start_a(code: &Code) -> (Spake2<Ed25519Group>, String) {
    let (state, msg) = Spake2::<Ed25519Group>::start_a(
        &code.password(),
        &Identity::new(HOLDER),
        &Identity::new(JOINER),
    );
    (state, URL_SAFE_NO_PAD.encode(msg))
}

impl Holder {
    /// Open a pairing to give `gift` to another machine of `group_id`.
    pub fn open(mailbox: &dyn Mailbox, group_id: &str, me: &str, gift: Gift) -> Result<Self> {
        // The slot is the relay's to give once the pairing is open; the
        // secret is all the password needs.
        let mut code = Code::make(100)?;
        let (state, msg) = start_a(&code);
        let opened = mailbox.pair_open(&msg)?;
        code.slot = opened.slot;
        Ok(Self {
            code,
            pairing_id: opened.pairing_id,
            expires_at: opened.expires_at,
            group_id: group_id.to_owned(),
            me: me.to_owned(),
            gift,
            state: Some(state),
        })
    }

    /// Look once, and act on an answer.
    pub fn step(&mut self, mailbox: &dyn Mailbox) -> Result<Held> {
        let (joiner, msg, confirm) = match mailbox.pair_look(&self.pairing_id)? {
            HolderSees::Waiting => return Ok(Held::Waiting),
            HolderSees::Closed => return Ok(Held::Closed),
            HolderSees::Answered {
                joiner,
                msg,
                confirm,
            } => (joiner, msg, confirm),
        };
        let state = self
            .state
            .take()
            .ok_or_else(|| anyhow!("this pairing has nothing left to answer with"))?;
        let transcript = transcript(&self.group_id, &self.pairing_id, &self.me, &joiner);
        let agreed = URL_SAFE_NO_PAD
            .decode(&msg)
            .ok()
            .and_then(|msg| state.finish(&msg).ok());
        let proof = URL_SAFE_NO_PAD.decode(&confirm).unwrap_or_default();
        let right = agreed.as_ref().is_some_and(|k| {
            constant_time::verify_slices_are_equal(&derive(k, "confirm", &transcript), &proof)
                .is_ok()
        });
        if !right {
            let (state, fresh) = start_a(&self.code);
            self.state = Some(state);
            return Ok(if mailbox.pair_wrong(&self.pairing_id, &fresh)? {
                Held::Wrong { joiner }
            } else {
                Held::Closed
            });
        }
        let k = agreed.expect("checked above");
        let mut nonce = [0u8; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow!("could not make a nonce"))?;
        let mut body = self.gift.to_json();
        aead_key(&derive(&k, "seal", &transcript))
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(transcript.as_bytes()),
                &mut body,
            )
            .map_err(|_| anyhow!("could not seal the key"))?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&body);
        mailbox.pair_send(&self.pairing_id, &URL_SAFE_NO_PAD.encode(sealed))?;
        Ok(Held::Sent { joiner })
    }
}

/// What a joiner's step came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Joined {
    Waiting,
    /// The holder said the code was wrong.
    Refused {
        tries_left: u64,
    },
    Got(Gift),
    Closed,
}

/// The new machine, having answered a pairing.
pub struct Joiner {
    pairing_id: String,
    seal: [u8; 32],
    transcript: String,
}

impl Joiner {
    /// Find the pairing `code` names in `group_id`, and answer it.
    pub fn answer(mailbox: &dyn Mailbox, group_id: &str, me: &str, code: &Code) -> Result<Self> {
        let found = mailbox.pair_find(code.slot)?;
        let (state, msg) = Spake2::<Ed25519Group>::start_b(
            &code.password(),
            &Identity::new(HOLDER),
            &Identity::new(JOINER),
        );
        let theirs = URL_SAFE_NO_PAD
            .decode(&found.msg)
            .map_err(|_| anyhow!("the pairing's first message isn't one"))?;
        let k = state
            .finish(&theirs)
            .map_err(|_| anyhow!("the pairing's first message isn't one"))?;
        let transcript = transcript(group_id, &found.pairing_id, &found.holder, me);
        let confirm = derive(&k, "confirm", &transcript);
        mailbox.pair_answer(
            &found.pairing_id,
            &URL_SAFE_NO_PAD.encode(msg),
            &URL_SAFE_NO_PAD.encode(confirm),
        )?;
        Ok(Self {
            pairing_id: found.pairing_id,
            seal: derive(&k, "seal", &transcript),
            transcript,
        })
    }

    /// Look once.
    pub fn step(&self, mailbox: &dyn Mailbox) -> Result<Joined> {
        let sealed = match mailbox.pair_wait(&self.pairing_id)? {
            JoinerSees::Answered => return Ok(Joined::Waiting),
            JoinerSees::Refused { tries_left } => return Ok(Joined::Refused { tries_left }),
            JoinerSees::Closed => return Ok(Joined::Closed),
            JoinerSees::Done { sealed } => sealed,
        };
        let bytes = URL_SAFE_NO_PAD
            .decode(sealed)
            .map_err(|_| anyhow!("what the other machine sent isn't sealed"))?;
        if bytes.len() < 12 + 16 {
            bail!("what the other machine sent isn't sealed");
        }
        let nonce: [u8; 12] = bytes[..12].try_into().expect("12 bytes");
        let mut body = bytes[12..].to_vec();
        let plain = aead_key(&self.seal)
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(self.transcript.as_bytes()),
                &mut body,
            )
            .map_err(|_| anyhow!("what the other machine sent doesn't open: pair again"))?;
        Gift::from_json(plain).map(Joined::Got)
    }
}
