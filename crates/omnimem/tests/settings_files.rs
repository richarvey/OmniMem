//! The settings files people start from list every setting the configuration
//! reference documents, so nothing has to be looked up to be found.

use std::path::Path;

fn repo_file(path: &str) -> String {
    let full = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("reading {}: {e}", full.display()))
}

/// The names in the first column of docs/configuration.md's tables, up to
/// the settings that are gone since 6.x.
fn documented_settings() -> Vec<String> {
    let docs = repo_file("docs/configuration.md");
    let current = docs.split("## Gone since 6.x").next().unwrap();
    let mut names = Vec::new();
    for line in current.lines() {
        let Some(first_cell) = line.strip_prefix("| `") else {
            continue;
        };
        let first_cell = first_cell.split(" |").next().unwrap();
        for name in first_cell.split(", ") {
            let name = name.trim_matches('`');
            // Names the settings file, so it can't be set inside one.
            if name != "OMNIMEM_ENV_FILE" {
                names.push(name.to_owned());
            }
        }
    }
    assert!(names.len() > 50, "found only {names:?}");
    names
}

#[test]
fn the_settings_files_list_every_documented_setting() {
    for file in ["packaging/linux/omnimem.env", ".env.example"] {
        let text = repo_file(file);
        let missing: Vec<_> = documented_settings()
            .into_iter()
            .filter(|name| {
                !text.lines().any(|line| {
                    line.trim_start_matches('#')
                        .starts_with(&format!("{name}="))
                })
            })
            .collect();
        assert!(missing.is_empty(), "{file} doesn't list {missing:?}");
    }
}

#[test]
fn the_settings_files_parse_to_what_they_show() {
    // Every line that sets something sets exactly what it says, comments
    // and all: the file the package installs is read by omnimem_core::env.
    let values = omnimem_core::env::parse_settings(&repo_file("packaging/linux/omnimem.env"));
    let get = |name: &str| values.get(name).map(String::as_str);
    assert_eq!(get("OMNIMEM_DB"), Some("/var/lib/omnimem/omnimem.db"));
    assert_eq!(get("HF_HOME"), Some("/var/lib/omnimem/huggingface"));
    assert_eq!(get("MCP_HOST"), Some("127.0.0.1"));
    assert_eq!(get("MCP_PORT"), Some("8765"));
    assert_eq!(values.len(), 4, "{values:?}");
}

/// The names of the fuzz targets, from `fuzz/Cargo.toml`'s `[[bin]]` tables.
fn fuzz_targets() -> Vec<String> {
    let manifest = repo_file("fuzz/Cargo.toml");
    let mut names: Vec<String> = manifest
        .split("[[bin]]")
        .skip(1)
        .filter_map(|table| {
            table
                .lines()
                .find_map(|line| line.trim().strip_prefix("name = "))
                .map(|name| name.trim_matches('"').to_owned())
        })
        .collect();
    names.sort();
    names
}

#[test]
fn the_nightly_job_fuzzes_every_target_there_is() {
    let workflow = repo_file(".forgejo/workflows/fuzz.yml");
    let line = workflow
        .lines()
        .find_map(|line| line.trim().strip_prefix("target: ["))
        .expect("the workflow's matrix of targets");
    let mut listed: Vec<String> = line
        .trim_end_matches(']')
        .split(',')
        .map(|name| name.trim().to_owned())
        .collect();
    listed.sort();
    let targets = fuzz_targets();
    assert!(targets.len() >= 8, "found only {targets:?}");
    assert_eq!(
        listed, targets,
        "a fuzz target the nightly job doesn't run, or one it runs that isn't there"
    );
}

#[test]
fn the_flatpak_scripts_quoted_block_has_no_apostrophe_in_it() {
    // The container's commands are one single-quoted string, so one
    // apostrophe in a comment ends it early. A pair of them still parses,
    // and fails only at the end of a long build.
    let script = repo_file("scripts/flatpak-package.sh");
    let opens = "bash -euo pipefail -c '";
    let start = script.find(opens).expect("the quoted block") + opens.len();
    let end = start + script[start..].find("\n    '\n").expect("its end");
    let block = &script[start..end];
    assert!(
        block.contains("flatpak-builder"),
        "not the block this means"
    );
    let line = block.lines().position(|line| line.contains('\''));
    assert_eq!(
        line.map(|at| block.lines().nth(at).unwrap_or_default().trim()),
        None,
        "an apostrophe inside the single-quoted block"
    );
}
