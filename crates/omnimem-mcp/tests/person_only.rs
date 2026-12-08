//! Trust is a person's call, and so is settling what telepathy leaves for a
//! person (`CLAUDE.md`, "Trust is a person's call"). The engine calls that
//! change either are only for the panel and the CLI. This holds the line
//! where it can be broken: nothing in this crate, which is every way an
//! agent reaches OmniMem, names them.

use std::path::Path;

/// The engine calls only a person may make, through the panel or the CLI.
const PERSON_ONLY: [&str; 4] = [
    "set_trust",
    "confirm_from_source",
    "settle_conflict",
    "settle_trust_conflict",
];

fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push((
                path.display().to_string(),
                std::fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

#[test]
fn no_mcp_path_reaches_trust_or_a_telepathy_conflict() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 5, "the crate's sources were found");
    for (path, text) in &files {
        for call in PERSON_ONLY {
            assert!(
                !text.contains(&format!("{call}(")),
                "{path} calls {call}, which only a person may: keep it to the panel and the CLI"
            );
        }
    }
}
