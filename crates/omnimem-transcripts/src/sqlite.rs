//! A client's SQLite file, opened so that nothing is written to it or
//! beside it.
//!
//! Every query here is fixed text: nothing read from a database is ever put
//! into SQL. Values are taken as whatever type the row holds, since SQLite
//! lets a column hold any, and a file from somewhere else may not be what
//! its name says.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Params, Row};

use crate::adapter::ParseError;

/// The sixteen bytes every SQLite file starts with.
pub(crate) const MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Whether the file is an SQLite database by its first bytes, whatever it
/// is called. A file that can't be read, or is shorter than the header,
/// isn't one.
pub(crate) fn is_database(path: &Path) -> bool {
    use std::io::Read as _;
    let mut magic = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && &magic == MAGIC
}

/// The most one value may be. A query asks for a longer one as NULL
/// ([`bounded`]), so it never reaches this program's own memory. (SQLite
/// itself still loads a value to measure it, up to its own limit.)
pub(crate) const MAX_VALUE_BYTES: i64 = 64 * 1024 * 1024;

/// The most rows one query may give. Every query here is for one session's
/// worth of something, or a store's list of sessions.
pub(crate) const MAX_ROWS: usize = 250_000;

/// The name of a file as a `file:` URI's path: everything but the plainest
/// characters percent-encoded, so nothing in a name is read as a parameter.
fn uri_path(path: &Path) -> Option<String> {
    use std::fmt::Write as _;
    let text = path.to_str()?;
    let text = if cfg!(windows) {
        // C:\a\b is file:///C:/a/b.
        let text = text.replace('\\', "/");
        if text.as_bytes().get(1) == Some(&b':') {
            format!("/{text}")
        } else {
            text
        }
    } else {
        text.to_owned()
    };
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    Some(out)
}

/// Open a database read-only, leaving nothing behind.
///
/// A database in WAL mode can't be read through an ordinary read-only
/// connection without SQLite making its `-wal` and `-shm` files beside it
/// if they aren't there, and a read-only connection can't take them away
/// again. So when there is no `-wal` file (the client isn't running, and
/// everything it wrote is in the database itself) the file is opened as
/// immutable, which reads it as it is and touches nothing. When there is
/// one, the client's latest writes are in it: the ordinary read-only open
/// reads them, uses the files the client already made, and waits briefly for
/// a lock before giving up.
pub(crate) fn open(path: &Path) -> Result<Connection, ParseError> {
    // A file that isn't there is not a database to be made.
    if !path.is_file() {
        return Err(ParseError::Unreadable);
    }
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    connect(path, !Path::new(&log).exists())
}

/// Open a database whose owner keeps it open and writes to it all day,
/// such that the owner is never made to wait and nothing is made beside it.
///
/// In WAL mode a reader doesn't block a writer, and the newest of the
/// owner's writes are in the `-wal` it already has, so the file is read
/// through that; without both the `-wal` and its `-shm` there (the owner
/// has closed it) it is read as it stands. In rollback-journal mode a
/// reader's lock CAN block the owner's commit, so the file is only ever
/// opened as immutable, which takes no lock, and not at all while a
/// `-journal` says a write is under way: [`ParseError::Busy`], and the
/// caller reads it another time.
pub(crate) fn open_beside_its_writer(path: &Path) -> Result<Connection, ParseError> {
    use std::io::Read as _;
    let mut header = [0u8; 20];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|_| ParseError::Unreadable)?;
    if &header[..16] != MAGIC {
        return Err(ParseError::Unreadable);
    }
    // Bytes 18 and 19 are the file format's write and read versions: 2 is
    // WAL, 1 is a rollback journal.
    let wal_mode = header[18] == 2 && header[19] == 2;
    let beside = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        Path::new(&name).exists()
    };
    match (wal_mode, beside("-wal"), beside("-shm"), beside("-journal")) {
        (true, true, true, _) => connect(path, false),
        // A log with no index beside it: opening would make one.
        (true, true, false, _) => Err(ParseError::Busy),
        (false, _, _, true) => Err(ParseError::Busy),
        _ => connect(path, true),
    }
}

/// A read-only connection, immutable (no locks, no other file looked at or
/// made) or ordinary.
fn connect(path: &Path, immutable: bool) -> Result<Connection, ParseError> {
    let read_only = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    // A path that isn't text can't be written as a URI, and without one
    // there is no opening it as immutable: not opened at all, sooner than
    // opened in the way that can leave files beside it.
    let uri = uri_path(path).ok_or(ParseError::Unreadable)?;
    let conn = if immutable {
        Connection::open_with_flags(
            format!("file:{uri}?immutable=1"),
            read_only | OpenFlags::SQLITE_OPEN_URI,
        )
    } else {
        Connection::open_with_flags(path, read_only)
    }
    .map_err(|_| ParseError::Unreadable)?;
    let _ = conn.busy_timeout(Duration::from_secs(2));
    // Read-only twice over, and nothing a file's own schema defines (a view,
    // a trigger) may call out of it. A file these can't be set on isn't read.
    conn.pragma_update(None, "query_only", true)
        .and_then(|()| conn.pragma_update(None, "trusted_schema", false))
        .and_then(|()| conn.pragma_update(None, "cell_size_check", true))
        .map_err(|_| ParseError::Unreadable)?;
    Ok(conn)
}

/// `column` when it is no longer than [`MAX_VALUE_BYTES`], else NULL.
pub(crate) fn bounded(column: &str) -> String {
    format!("CASE WHEN length(CAST(`{column}` AS BLOB)) <= {MAX_VALUE_BYTES} THEN `{column}` END")
}

/// Run a query and map each row. An error, here or partway through the
/// rows, is the file not being the database it was taken for.
pub(crate) fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    mut map: impl FnMut(&Row<'_>) -> T,
) -> Result<Vec<T>, ParseError> {
    let broken = |_| ParseError::Malformed("SQLite database");
    let mut statement = conn.prepare(sql).map_err(broken)?;
    let mut rows = statement.query(params).map_err(broken)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(broken)? {
        if out.len() >= MAX_ROWS {
            return Err(ParseError::Malformed("SQLite database"));
        }
        out.push(map(row));
    }
    Ok(out)
}

/// The names of the tables in the file.
pub(crate) fn tables(conn: &Connection) -> Result<HashSet<String>, ParseError> {
    let names = rows(
        conn,
        "SELECT name FROM sqlite_master WHERE type = 'table'",
        [],
        |row| text(row, 0),
    )?;
    Ok(names.into_iter().collect())
}

/// The names of a table's columns. `table` is one of ours, never a file's.
pub(crate) fn columns(
    conn: &Connection,
    table: &'static str,
) -> Result<HashSet<String>, ParseError> {
    let names = rows(
        conn,
        &format!("SELECT name FROM pragma_table_info('{table}')"),
        [],
        |row| text(row, 0),
    )?;
    Ok(names.into_iter().collect())
}

/// A column as text, whatever it is stored as. NULL is the empty string.
pub(crate) fn text(row: &Row<'_>, index: usize) -> String {
    match row.get_ref(index) {
        Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => {
            String::from_utf8_lossy(bytes).into_owned()
        }
        Ok(ValueRef::Integer(number)) => number.to_string(),
        Ok(ValueRef::Real(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// A column as a number, when it is one.
pub(crate) fn number(row: &Row<'_>, index: usize) -> Option<f64> {
    match row.get_ref(index) {
        Ok(ValueRef::Integer(number)) => Some(number as f64),
        Ok(ValueRef::Real(number)) => Some(number),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_files_name_cannot_add_a_parameter_to_its_uri() {
        if cfg!(windows) {
            return;
        }
        assert_eq!(
            uri_path(Path::new("/home/dev/.local/share/opencode/opencode.db")).unwrap(),
            "/home/dev/.local/share/opencode/opencode.db"
        );
        assert_eq!(
            uri_path(Path::new("/a b/c?mode=rwc&x#y%z.db")).unwrap(),
            "/a%20b/c%3Fmode%3Drwc%26x%23y%25z.db"
        );
    }
}
