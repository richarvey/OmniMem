//! A client's SQLite file, opened so that nothing is written to it.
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

/// The most one value may be. A query asks for a longer one as NULL
/// ([`bounded`]), so it is never read into memory.
pub(crate) const MAX_VALUE_BYTES: i64 = 64 * 1024 * 1024;

/// Open a database read-only. The client may have it open too, so a lock is
/// waited for briefly and then given up on.
pub(crate) fn open(path: &Path) -> Result<Connection, ParseError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| ParseError::Unreadable)?;
    let _ = conn.busy_timeout(Duration::from_secs(2));
    // Read-only twice over, and nothing a file's own schema defines (a view,
    // a trigger) may call out of it.
    let _ = conn.pragma_update(None, "query_only", true);
    let _ = conn.pragma_update(None, "trusted_schema", false);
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
