//! What every client's reader has in common.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::model::{Client, RawSession};

/// Bytes to read, and what is known about where they came from.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The file's name or path, for a hint at what it is. An upload has only
    /// a name.
    pub name: &'a str,
    /// The bytes to read: the whole file, or the part after `offset`.
    pub bytes: &'a [u8],
    /// Where in the file `bytes` starts. Non-zero only for an append-only
    /// log being carried on from where it was last read.
    pub offset: u64,
    /// The start of the file (as much as the caller chose to read), for an
    /// adapter whose format says who the session is only in its first lines.
    /// The same as the start of `bytes` when `offset` is 0.
    pub head: &'a [u8],
    /// Whether the file has stopped changing. A log still being written is
    /// read only as far as a point it can safely be carried on from.
    pub settled: bool,
}

impl<'a> Input<'a> {
    /// A whole file that isn't going to change: an upload, an export, a test.
    pub fn whole(name: &'a str, bytes: &'a [u8]) -> Self {
        Self {
            name,
            bytes,
            offset: 0,
            head: bytes,
            settled: true,
        }
    }
}

/// What an adapter made of an [`Input`].
#[derive(Debug, Default)]
pub struct Parsed {
    pub sessions: Vec<RawSession>,
    /// How many of the input's bytes were read for good. Less than its
    /// length when the end is a half-written line, or a log still being
    /// written stops partway through an exchange: the next read starts there.
    pub consumed: u64,
    /// Lines or records that couldn't be read and were skipped.
    pub skipped: usize,
}

/// Why a file couldn't be read as what it was taken for. It says what is
/// wrong with the file's shape and never quotes it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("this doesn't look like a {0} session log")]
    NotThisFormat(&'static str),
    #[error("the file is not valid {0}")]
    Malformed(&'static str),
    #[error("{0}")]
    Unsupported(String),
    #[error("the file is too large to read ({0} bytes)")]
    TooLarge(u64),
    #[error("the file couldn't be opened or read")]
    Unreadable,
    /// Its owner is writing to it, and reading now could get in the way.
    #[error("the program that owns this file is writing to it just now; it will be read next time")]
    Busy,
}

/// How sure an adapter is that a file is its own, out of 100.
pub type Confidence = u8;

/// A reader for one client's session logs.
pub trait Adapter: Sync {
    fn client(&self) -> Client;

    /// A name for the format, for messages (`Claude Code JSONL`).
    fn format(&self) -> &'static str;

    /// How sure it is that `input` is its format, from the name and the
    /// first part of the bytes. 0 is "not mine".
    fn detect(&self, input: &Input<'_>) -> Confidence;

    /// Read the sessions in `input`.
    fn parse(&self, input: &Input<'_>) -> Result<Parsed, ParseError>;

    /// True for a log that only ever grows by whole lines, so a later read
    /// can start from [`Parsed::consumed`].
    fn append_only(&self) -> bool {
        false
    }

    /// The folders this client keeps sessions in on this machine, most
    /// likely first. They needn't exist.
    fn roots(&self, env: &Env) -> Vec<PathBuf>;

    /// The session files under one of its roots, in a fixed order.
    fn files(&self, root: &Path) -> Vec<PathBuf>;

    /// Read the sessions at `path`, one of the paths [`Adapter::files`]
    /// gave. This reads the file and hands its bytes to [`Adapter::parse`]:
    /// an adapter whose sessions are a folder of files or a database, which
    /// no single file's bytes hold, reads them its own way instead. `env` is
    /// for one whose files point at others by a setting.
    fn parse_path(&self, path: &Path, env: &Env) -> Result<Parsed, ParseError> {
        let _ = env;
        let bytes = read_file(path)?;
        self.parse(&Input::whole(&path.to_string_lossy(), &bytes))
    }
}

/// The most of one file an adapter reads into memory.
pub(crate) const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// A file's bytes, refused when there are more than [`MAX_FILE_BYTES`].
pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, ParseError> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|_| ParseError::Unreadable)?;
    let size = file.metadata().map_err(|_| ParseError::Unreadable)?.len();
    if size > MAX_FILE_BYTES {
        return Err(ParseError::TooLarge(size));
    }
    let mut bytes = Vec::new();
    // The size was checked a moment ago and the file may have grown since.
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ParseError::Unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ParseError::TooLarge(bytes.len() as u64));
    }
    Ok(bytes)
}

/// What discovery needs to know about the machine: the home folder and the
/// environment variables that move a client's files. Passed in, so tests
/// don't depend on the machine they run on.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    vars: Vec<(String, String)>,
}

impl Env {
    /// The real environment.
    pub fn from_process() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let home = var("HOME")
            .or_else(|| var("USERPROFILE"))
            .map(PathBuf::from);
        let vars = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        Self { home, vars }
    }

    /// A made-up one.
    pub fn new(home: impl Into<PathBuf>, vars: &[(&str, &str)]) -> Self {
        Self {
            home: Some(home.into()),
            vars: vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    /// With one more variable, over whatever the environment had for it: how
    /// a setting of OmniMem's own reaches an adapter.
    #[must_use]
    pub fn with(mut self, name: &str, value: &str) -> Self {
        self.vars.retain(|(known, _)| known != name);
        self.vars.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    /// A path under the home folder.
    pub fn home_join(&self, rest: &str) -> Option<PathBuf> {
        self.home.as_ref().map(|home| home.join(rest))
    }
}

/// SHA-256 of `bytes`, in hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The files directly in `dir` (or, with `depth` above 0, that many folders
/// down) that `keep` accepts, sorted, so discovery reads them in the same
/// order every time. A folder that can't be read is simply empty.
pub fn files_under(dir: &Path, depth: usize, keep: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(dir, depth, keep, &mut out);
    out.sort();
    out
}

fn walk(dir: &Path, depth: usize, keep: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Never through a symlink: a log folder that links out of itself
        // isn't followed.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth > 0 {
                walk(&path, depth - 1, keep, out);
            }
        } else if kind.is_file() && keep(&path) {
            out.push(path);
        }
    }
}
