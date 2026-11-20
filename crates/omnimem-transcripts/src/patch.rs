//! The patch format Codex's `apply_patch` takes, which OpenCode's `patch`
//! tool shares: `*** Begin Patch`, then a section for each file (`*** Add
//! File:`, `*** Update File:`, `*** Delete File:`) of `+`, `-` and context
//! lines.

use omnimem_scrub::RawText;

use crate::model::{RawFileChange, RawToolCall, ToolKind, ToolStatus};
use crate::text::input_text;

/// One file in a patch.
struct Patched {
    path: String,
    added: bool,
    updated: bool,
    before: String,
    after: String,
}

/// The files a patch touches (`*** Add File:`, `*** Update File:`, `***
/// Delete File:`), with the lines it takes out and puts in.
fn files_in(patch: &str) -> Vec<Patched> {
    let mut files: Vec<Patched> = Vec::new();
    for line in patch.lines() {
        let header = [
            ("*** Add File: ", true, false),
            ("*** Update File: ", false, true),
            ("*** Delete File: ", false, false),
        ]
        .into_iter()
        .find_map(|(prefix, added, updated)| Some((line.strip_prefix(prefix)?, added, updated)));
        if let Some((path, added, updated)) = header {
            files.push(Patched {
                path: path.trim().to_owned(),
                added,
                updated,
                before: String::new(),
                after: String::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("***") || line.starts_with("@@") {
            continue;
        }
        let (old, new, rest) = match line.as_bytes().first() {
            Some(b'+') => (false, true, line.get(1..)),
            Some(b'-') => (true, false, line.get(1..)),
            Some(b' ') => (true, true, line.get(1..)),
            _ => (false, false, None),
        };
        let rest = rest.unwrap_or_default();
        if old {
            file.before.push_str(rest);
            file.before.push('\n');
        }
        if new {
            file.after.push_str(rest);
            file.after.push('\n');
        }
    }
    files
}

/// A call that applies a patch: its input is the paths, and when the patch is of
/// one file, what it replaced there and what it left.
pub(crate) fn call(name: &str, patch: &str) -> RawToolCall {
    let files = files_in(patch);
    let paths = files
        .iter()
        .map(|f| f.path.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let whole_files = !files.is_empty() && files.iter().all(|f| f.added);
    let single = files.len() == 1;
    let file = files.into_iter().next().map(|file| RawFileChange {
        path: RawText::new(file.path),
        before: (single && file.updated).then(|| RawText::new(file.before)),
        after: (single && (file.updated || file.added)).then(|| RawText::new(file.after)),
    });
    RawToolCall {
        name: RawText::from(name),
        kind: if whole_files {
            ToolKind::Write
        } else {
            ToolKind::Edit
        },
        input: input_text(&paths),
        output: RawText::default(),
        status: ToolStatus::Unknown,
        exit_code: None,
        file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_gives_its_paths_and_one_files_change() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@ fn main\n keep\n-old\n+new\n*** End Patch\n";
        let files = files_in(patch);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[0].before, "keep\nold\n");
        assert_eq!(files[0].after, "keep\nnew\n");
        let edit = call("apply_patch", patch);
        assert_eq!(edit.kind, ToolKind::Edit);
        let file = edit.file.unwrap();
        assert!(file.before.is_some() && file.after.is_some());

        let added = call(
            "apply_patch",
            "*** Begin Patch\n*** Add File: b.txt\n+hello\n*** End Patch",
        );
        assert_eq!(added.kind, ToolKind::Write);
        let file = added.file.unwrap();
        assert!(file.before.is_none() && file.after.is_some());

        let two = call(
            "apply_patch",
            "*** Add File: b.txt\n+hello\n*** Delete File: c.txt\n",
        );
        assert_eq!(two.kind, ToolKind::Edit);
        let file = two.file.unwrap();
        assert!(file.before.is_none() && file.after.is_none());
    }
}
