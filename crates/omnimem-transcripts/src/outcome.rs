//! What a call's own output says of how it went, whatever the client
//! recorded.
//!
//! A client's "it worked" hides two things. One is a test, build or lint
//! command whose exit status something later in the command line took
//! (`cargo test | tail`, `make; echo done`): the shell reports the last
//! command's, so the log has a pass while the output says `test result:
//! FAILED`. The other is a call that asks how a CI run went: the asking
//! worked, and the answer was that the run failed.
//!
//! Both are read from scrubbed output by plain checks in a fixed order, so
//! the same output always reads the same way. The markers are ones a tool
//! prints only when it failed, and they count only for a command that is a
//! check: `grep -rn "could not compile" src/` is a search that worked.
//!
//! The CI formats are from each tool's source, not its documentation, as of
//! November 2026: gh's `pkg/cmd/run/shared` (`Symbol`: `X` before a failed
//! run, job or step, `✓` passed, `*` under way, `-` skipped),
//! `pkg/cmd/run/watch` (`completed with '<conclusion>'`),
//! `pkg/cmd/pr/checks/output.go` (off a terminal, a line a check: its name,
//! then `pass`, `fail`, `pending` or `skipping`, tabs between), and glab's
//! `internal/commands/ci/status` (`Pipeline state: <status>`). An answer in
//! JSON (gh's `--json`, and the MCP servers that report a run) is read by its
//! `status`, `conclusion` and `state` values, which are the words GitHub's,
//! GitLab's and Forgejo's APIs use.

use serde::{Deserialize, Serialize};

use crate::model::{CiOutcome, ToolKind};

/// How much of an output is looked at for a hidden failure, as `classify`.
const LOOK: usize = 6000;

/// What a shell command is for, where that is something that passes or
/// doesn't. `Ci` is never read from a command's words: it is given to a call
/// that reported how a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    Test,
    Build,
    Lint,
    Ci,
}

/// `needle` in `text` as words of their own: `make` in `make test` and in
/// `cd x && make`, not in `cmake` or `Makefile`.
fn has_words(text: &str, needle: &str) -> bool {
    let part_of_a_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(needle).any(|(at, found)| {
        let before = text[..at].chars().next_back();
        let after = text[at + found.len()..].chars().next();
        !before.is_some_and(part_of_a_word) && !after.is_some_and(part_of_a_word)
    })
}

/// What a shell command is for, from its words.
pub fn goal_of(command: &str) -> Option<Goal> {
    let lower = command.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| has_words(&lower, n));
    if has(&[
        "cargo test",
        "cargo nextest",
        "pytest",
        "npm test",
        "npm run test",
        "pnpm test",
        "yarn test",
        "bun test",
        "go test",
        "jest",
        "vitest",
        "rspec",
        "phpunit",
        "mvn test",
        "gradle test",
        "ctest",
        "make test",
        "make check",
        "dotnet test",
        "deno test",
        "unittest",
        "tox",
    ]) {
        Some(Goal::Test)
    } else if has(&[
        "clippy",
        "eslint",
        "ruff",
        "flake8",
        "mypy",
        "cargo fmt",
        "prettier",
        "rubocop",
        "golangci-lint",
        "shellcheck",
        "tsc --noemit",
        "pylint",
    ]) {
        Some(Goal::Lint)
    } else if has(&[
        "cargo build",
        "cargo check",
        "npm run build",
        "pnpm build",
        "yarn build",
        "go build",
        "mvn package",
        "mvn compile",
        "gradle build",
        "make",
        "tsc",
        "cmake --build",
        "dotnet build",
        "docker build",
        "flatpak-builder",
        "webpack",
        "vite build",
    ]) {
        Some(Goal::Build)
    } else {
        None
    }
}

/// A digit, then `word`: `1 failed`, `12 errors`.
fn counted(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let before = &line[..at];
        let digits = before.len() - before.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        // A number, and not nought.
        digits > 0 && before[before.len() - digits..].contains(|c: char| c != '0')
    })
}

/// Whether a test, build or lint command's output says it failed, though
/// the client has it down as having worked. `command` and `output` are
/// scrubbed.
pub(crate) fn hidden_failure(kind: ToolKind, command: &str, output: &str) -> bool {
    if kind != ToolKind::Shell {
        return false;
    }
    let Some(goal) = goal_of(command) else {
        return false;
    };
    let text: String = output.chars().take(LOOK).collect();
    let lower = text.to_lowercase();
    let checks_format = command.contains("--check");
    lower.lines().map(str::trim).any(|line| {
        // What a compiler or a build tool says, whatever was being run.
        let building = line.starts_with("error: could not compile")
            || line.starts_with("error: aborting due to")
            || line.starts_with("error[e0")
            || line.starts_with("npm err!")
            || line.starts_with("npm error")
            || (line.starts_with("make") && line.contains("*** [") && !line.ends_with("(ignored)"))
            || line
                .split("error ts")
                .nth(1)
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        let testing = goal == Goal::Test
            && (line.starts_with("test result: failed")
                || line.starts_with("error: test failed")
                || line.starts_with("--- fail")
                || line == "fail"
                || line.starts_with("fail\t")
                // pytest's last line, and its short summary.
                || (line.starts_with('=')
                    && line.ends_with('=')
                    && (counted(line, " failed") || counted(line, " error")))
                || (line.starts_with("failed ") && line.contains("::"))
                // jest's and vitest's tallies.
                || ((line.starts_with("tests")
                    || line.starts_with("test suites")
                    || line.starts_with("test files"))
                    && counted(line, " failed")));
        let linting = goal == Goal::Lint
            && ((line.starts_with('✖') && line.contains("problem") && counted(line, " error"))
                || (line.starts_with("found ") && counted(line, " error"))
                || (checks_format && line.starts_with("diff in ")));
        building || testing || linting
    })
}

/// What a call said of a CI run, and where in its output it said a run
/// failed: how many characters in, for an excerpt to start there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reported {
    pub outcome: CiOutcome,
    pub at: usize,
}

/// Which of a shell's commands reports one run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    GhRun,
    GhChecks,
    Glab,
}

fn asked(command: &str) -> Option<Asked> {
    let lower = command.to_lowercase();
    // Its logs are not its outcome, and say "failed" for their own reasons.
    let views = has_words(&lower, "gh run view") && !lower.contains("--log");
    if views || has_words(&lower, "gh run watch") {
        Some(Asked::GhRun)
    } else if has_words(&lower, "gh pr checks") {
        Some(Asked::GhChecks)
    } else if has_words(&lower, "glab ci status") {
        Some(Asked::Glab)
    } else {
        None
    }
}

/// Whether a tool that isn't a shell reports how one CI run went: by its
/// name, which for an MCP server's tool is what follows the last `__`. A
/// tool that lists a branch's runs is history, with failures long since put
/// right in it, and isn't one.
fn reports_a_run(name: &str) -> bool {
    let tool = name.rsplit("__").next().unwrap_or(name).to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| tool.contains(n));
    has(&[
        "action_run",
        "action_job",
        "workflow_run",
        "workflow_job",
        "pipeline",
        "check_run",
        "check_suite",
        "commit_status",
        "build_status",
        "ci_status",
    ]) && !has(&[
        "log", "artifact", "usage", "cancel", "rerun", "retry", "dispatch", "trigger", "delete",
        "create", "runner", "secret", "variable",
    ]) && !["runs", "pipelines", "statuses", "suites", "tasks"]
        .iter()
        .any(|end| tool.ends_with(end))
}

/// The start of the JSON object that holds byte `at`, or `at` itself: back
/// to the `{` that isn't closed before it. Braces inside strings are counted
/// like any other, which is good enough for where an excerpt starts.
fn object_start(text: &str, at: usize) -> usize {
    let mut depth = 0usize;
    for (index, byte) in text.as_bytes()[..at].iter().enumerate().rev().take(4000) {
        match byte {
            b'}' => depth += 1,
            b'{' if depth == 0 => return index,
            b'{' => depth -= 1,
            _ => {}
        }
    }
    at
}

/// A JSON answer's outcome: every `"status"`, `"conclusion"` and `"state"`
/// with a string for its value. One that failed makes it a failure, wherever
/// the others stand; else one still under way makes it pending.
fn json_outcome(text: &str) -> Option<(CiOutcome, usize)> {
    // ASCII only, so a byte offset here is one in `text`.
    let lower = text.to_ascii_lowercase();
    let (mut failed, mut pending, mut passed) = (None, false, false);
    for key in ["\"status\"", "\"conclusion\"", "\"state\""] {
        for (at, _) in lower.match_indices(key) {
            let rest = lower[at + key.len()..].trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let Some(rest) = rest.trim_start().strip_prefix('"') else {
                continue;
            };
            let Some(value) = rest.split('"').next().filter(|v| v.len() <= 24) else {
                continue;
            };
            match value {
                "failure" | "failed" | "timed_out" | "startup_failure" => {
                    failed = Some(failed.map_or(at, |first: usize| first.min(at)));
                }
                // The word the commit status API has for a check that broke.
                "error" if key == "\"state\"" => {
                    failed = Some(failed.map_or(at, |first: usize| first.min(at)));
                }
                "running"
                | "pending"
                | "queued"
                | "in_progress"
                | "waiting"
                | "requested"
                | "created"
                | "preparing"
                | "scheduled"
                | "waiting_for_resource"
                | "blocked"
                | "manual" => pending = true,
                "success" | "passed" | "succeeded" => passed = true,
                // `completed`, `cancelled`, `skipped`: neither way.
                _ => {}
            }
        }
    }
    match failed {
        Some(at) => Some((CiOutcome::Failed, object_start(text, at))),
        None if pending => Some((CiOutcome::Pending, 0)),
        None if passed => Some((CiOutcome::Passed, 0)),
        None => None,
    }
}

/// What gh or glab printed, a line at a time. The byte offset is where the
/// first failing line starts.
fn text_outcome(asked: Asked, text: &str) -> Option<(CiOutcome, usize)> {
    let (mut failed, mut pending, mut passed) = (None, false, false);
    let fail = |at: usize, failed: &mut Option<usize>| {
        failed.get_or_insert(at);
    };
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let at = offset;
        offset += line.len();
        let line = line.trim_end();
        match asked {
            Asked::GhRun => {
                if let Some(rest) = line.split("completed with '").nth(1) {
                    match rest.split('\'').next().unwrap_or_default() {
                        // It watched to the end: the lines above, from
                        // while the run was under way, no longer count.
                        "success" => (pending, passed) = (false, true),
                        "failure" | "timed_out" | "startup_failure" => fail(at, &mut failed),
                        _ => {}
                    }
                } else if line.starts_with("X ") {
                    fail(at, &mut failed);
                } else if line.starts_with("* ") {
                    pending = true;
                } else if line.starts_with("✓ ") {
                    passed = true;
                }
            }
            Asked::GhChecks => {
                match line.split('\t').nth(1) {
                    Some("fail") => fail(at, &mut failed),
                    Some("pending") => pending = true,
                    Some("pass") => passed = true,
                    _ => {}
                }
                // And what it says on a terminal.
                if line.contains("Some checks were not successful") {
                    fail(at, &mut failed);
                } else if line.contains("Some checks are still pending") {
                    pending = true;
                } else if line.contains("All checks were successful") {
                    passed = true;
                }
            }
            Asked::Glab => {
                if let Some(state) = line.trim_start().strip_prefix("Pipeline state:") {
                    // It prints the state again each time it looks: the last
                    // is how the pipeline ended.
                    (failed, pending, passed) = match state.trim() {
                        "failed" => (Some(at), false, false),
                        "success" => (None, false, true),
                        _ => (None, true, false),
                    };
                }
            }
        }
    }
    match failed {
        Some(at) => Some((CiOutcome::Failed, at)),
        None if pending => Some((CiOutcome::Pending, 0)),
        None if passed => Some((CiOutcome::Passed, 0)),
        None => None,
    }
}

/// What a call said of a CI run, or `None` for a call that isn't a report
/// of one or whose output says nothing either way. `name`, `input` and
/// `output` are scrubbed.
pub(crate) fn ci_report(kind: ToolKind, name: &str, input: &str, output: &str) -> Option<Reported> {
    let found = if kind == ToolKind::Shell {
        let asked = asked(input)?;
        json_outcome(output).or_else(|| text_outcome(asked, output))
    } else if reports_a_run(name) {
        json_outcome(output)
    } else {
        None
    };
    found.map(|(outcome, byte)| Reported {
        outcome,
        // `byte` is where an ASCII character or a line starts.
        at: output
            .get(..byte)
            .map_or(0, |before| before.chars().count()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_is_read_from_whole_words() {
        assert_eq!(goal_of("cargo test -p ledger"), Some(Goal::Test));
        assert_eq!(goal_of("cd app && npx jest --ci"), Some(Goal::Test));
        assert_eq!(goal_of("python3 -m pytest -q"), Some(Goal::Test));
        assert_eq!(
            goal_of("./node_modules/.bin/tsc --noEmit"),
            Some(Goal::Lint)
        );
        assert_eq!(
            goal_of("CARGO_BUILD_JOBS=2 cargo clippy --all-targets"),
            Some(Goal::Lint)
        );
        assert_eq!(goal_of("make -j4"), Some(Goal::Build));
        assert_eq!(goal_of("cmake --build out"), Some(Goal::Build));
        // Not a word of its own.
        assert_eq!(goal_of("cat Makefile"), None);
        assert_eq!(goal_of("cmake -S . -B out"), None);
        assert_eq!(goal_of("ls majestic/ truffles/"), None);
        assert_eq!(goal_of("git status"), None);
    }

    #[test]
    fn a_failure_the_exit_status_hid_is_read_from_the_output() {
        let shell = ToolKind::Shell;
        for (command, output) in [
            (
                "cargo test 2>&1 | tail -3",
                "test tide::neap ... FAILED\n\ntest result: FAILED. 11 passed; 1 failed; 0 ignored\n",
            ),
            (
                "cargo clippy --all-targets -- -D warnings 2>&1 | grep -A8 '^error'; ./ship.sh",
                "error: this boolean expression can be simplified\n   --> src/logs.rs:238:8\nerror: could not compile `ledger` (lib) due to 1 previous error\npushed\n",
            ),
            (
                "cargo build 2>&1 | head -5",
                "error[E0364]: `from_lines` is only public within the crate\n",
            ),
            (
                "pytest -q | tail -1",
                "=========== 2 failed, 31 passed in 0.84s ===========\n",
            ),
            (
                "pytest -q; echo done",
                "FAILED tests/test_tides.py::test_neap - assert 3 == 4\ndone\n",
            ),
            (
                "go test ./... | tee out.txt",
                "--- FAIL: TestNeap (0.00s)\nFAIL\tledger/tide\t0.004s\n",
            ),
            (
                "npx jest 2>&1 | tail -4",
                "Tests:       1 failed, 14 passed, 15 total\n",
            ),
            ("npm run build | cat", "npm error code ELIFECYCLE\n"),
            ("make test; true", "make: *** [Makefile:12: test] Error 1\n"),
            (
                "npx tsc --noEmit | head",
                "src/tide.ts(4,7): error TS2322: Type 'string' is not assignable\n",
            ),
            (
                "npx eslint . | tail -2",
                "✖ 3 problems (2 errors, 1 warning)\n",
            ),
            ("ruff check . | tail -1", "Found 4 errors.\n"),
            (
                "cargo fmt --all --check | head -3",
                "Diff in /src/tide.rs:12:\n",
            ),
        ] {
            assert!(hidden_failure(shell, command, output), "{command}");
        }
    }

    #[test]
    fn a_check_that_passed_and_a_search_that_found_the_words_are_left_alone() {
        let shell = ToolKind::Shell;
        for (command, output) in [
            (
                "cargo test 2>&1 | tail -1",
                "test result: ok. 12 passed; 0 failed; 0 ignored\n",
            ),
            (
                "pytest -q | tail -1",
                "=========== 33 passed in 0.84s ===========\n",
            ),
            (
                "pytest -q | tail -1",
                "=========== 33 passed, 0 failed in 0.84s ===========\n",
            ),
            ("npx jest | tail -4", "Tests:       15 passed, 15 total\n"),
            (
                "npx eslint . | tail -2",
                "✖ 2 problems (0 errors, 2 warnings)\n",
            ),
            ("ruff check .", "Found 0 errors.\nAll checks passed!\n"),
            (
                "make -k all",
                "make: *** [Makefile:12: docs] Error 1 (ignored)\n",
            ),
            ("cargo build 2>&1 | grep -c 'error\\[E0'", "0\n"),
            // A warning is not a failure, and nor is the word in passing.
            (
                "cargo build",
                "warning: unused variable: `error`\n    Finished `dev` profile\n",
            ),
            (
                "cargo test",
                "test errors::could_not_compile_is_reported ... ok\n",
            ),
            // Not a check at all: a search that found what it looked for.
            (
                "grep -rn 'could not compile' docs/",
                "docs/faq.md:4:error: could not compile `x`\n",
            ),
            ("cat build.log", "error: could not compile `ledger`\n"),
        ] {
            assert!(
                !hidden_failure(shell, command, output),
                "{command}: {output}"
            );
        }
        // And only a shell command is one.
        assert!(!hidden_failure(
            ToolKind::Read,
            "cargo test",
            "test result: FAILED\n"
        ));
    }

    fn outcome(kind: ToolKind, name: &str, input: &str, output: &str) -> Option<CiOutcome> {
        ci_report(kind, name, input, output).map(|r| r.outcome)
    }

    #[test]
    fn a_run_is_read_from_what_gh_and_glab_print() {
        let shell = |input: &str, output: &str| outcome(ToolKind::Shell, "Bash", input, output);
        let view = "\nX main CI · 9821\nTriggered via push about 1 hour ago\n\nJOBS\n✓ lint in 41s (ID 71)\nX build in 1m2s (ID 72)\n  ✓ Set up job\n  X Run tests\n";
        assert_eq!(shell("gh run view 9821", view), Some(CiOutcome::Failed));
        // The excerpt starts at the run's own line.
        assert_eq!(
            ci_report(ToolKind::Shell, "Bash", "gh run view 9821", view)
                .unwrap()
                .at,
            1
        );
        assert_eq!(
            shell(
                "gh run view 9822",
                "\n✓ main CI · 9822\n\nJOBS\n✓ lint in 41s (ID 73)\n✓ build in 1m (ID 74)\n"
            ),
            Some(CiOutcome::Passed)
        );
        assert_eq!(
            shell(
                "gh run view 9823",
                "\n* main CI · 9823\n\nJOBS\n✓ lint in 41s (ID 75)\n* build (ID 76)\n"
            ),
            Some(CiOutcome::Pending)
        );
        assert_eq!(
            shell(
                "gh run watch 9821",
                "X Run CI (9821) completed with 'failure'\n"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            shell(
                "gh run watch 9822",
                "* main CI · 9822\n\n✓ Run CI (9822) completed with 'success'\n"
            ),
            Some(CiOutcome::Passed)
        );
        assert_eq!(
            shell(
                "gh run view 9821 --json conclusion,status",
                "{\"conclusion\":\"failure\",\"status\":\"completed\"}\n"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            shell(
                "gh pr checks 12 || true",
                "lint\tpass\t41s\thttps://example.test/1\t\nbuild\tfail\t1m2s\thttps://example.test/2\t\n"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            shell(
                "gh pr checks 12",
                "lint\tpass\t41s\thttps://example.test/1\t\nbuild\tpending\t0\thttps://example.test/2\t\n"
            ),
            Some(CiOutcome::Pending)
        );
        assert_eq!(
            shell(
                "glab ci status",
                "(running) • 00m 05s\ttest\t\tunit\n\nPipeline state: running\n\n(failed) • 01m 02s\ttest\t\tunit\n\nPipeline state: failed\n\n"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            shell("glab ci status", "Pipeline state: success\n"),
            Some(CiOutcome::Passed)
        );
        // Its logs aren't its outcome, a list of runs is history, and a
        // command that printed nothing of the kind said nothing.
        assert_eq!(
            shell(
                "gh run view 9821 --log-failed",
                "build\tRun tests\tX expected 3\n"
            ),
            None
        );
        assert_eq!(
            shell(
                "gh run list",
                "completed\tfailure\tfix\tCI\tmain\tpush\t9821\n"
            ),
            None
        );
        assert_eq!(
            shell(
                "gh run view 9821",
                "could not find any workflow run with ID 9821\n"
            ),
            None
        );
        assert_eq!(shell("echo 'X marks the spot'", "X marks the spot\n"), None);
    }

    #[test]
    fn a_run_is_read_from_what_an_mcp_server_answers() {
        let jobs = "[{\"id\":77859,\"run_id\":75370,\"name\":\"Linux amd64\",\"runs_on\":[\"linux\"],\"status\":\"success\"},{\"id\":77860,\"run_id\":75370,\"name\":\"Linux arm64\",\"needs\":null,\"status\":\"failure\"},{\"id\":77861,\"name\":\"macOS arm64\",\"status\":\"running\"}]";
        let report = ci_report(
            ToolKind::Other,
            "mcp__forgejo__list_action_run_jobs",
            "{\"run_id\":75370}",
            jobs,
        )
        .unwrap();
        assert_eq!(report.outcome, CiOutcome::Failed);
        // The excerpt starts at the job that failed.
        let from: String = jobs.chars().skip(report.at).collect();
        assert!(from.starts_with("{\"id\":77860,"), "{from}");

        let tool = |name: &str, output: &str| outcome(ToolKind::Other, name, "{}", output);
        assert_eq!(
            tool(
                "mcp__forgejo__list_action_run_jobs",
                "[{\"name\":\"a\",\"status\":\"success\"},{\"name\":\"b\",\"status\":\"running\"}]"
            ),
            Some(CiOutcome::Pending)
        );
        assert_eq!(
            tool(
                "mcp__forgejo__list_action_run_jobs",
                "[{\"name\":\"a\",\"status\":\"success\"},{\"name\":\"b\",\"status\":\"skipped\"}]"
            ),
            Some(CiOutcome::Passed)
        );
        assert_eq!(
            tool(
                "mcp__github__get_workflow_run",
                "{\"id\":1,\"status\": \"completed\", \"conclusion\": \"failure\"}"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            tool(
                "get_combined_commit_status",
                "{\"state\":\"error\",\"statuses\":[]}"
            ),
            Some(CiOutcome::Failed)
        );
        assert_eq!(
            tool(
                "mcp__gitlab__get_pipeline",
                "{\"id\":4,\"status\":\"failed\"}"
            ),
            Some(CiOutcome::Failed)
        );
        // History, logs, and tools that have nothing to do with a run.
        let failed = "[{\"status\":\"failure\"}]";
        for name in [
            "mcp__forgejo__list_action_runs",
            "mcp__github__list_workflow_runs",
            "mcp__gitlab__list_pipelines",
            "mcp__forgejo__get_action_job_logs",
            "mcp__forgejo__cancel_action_run",
            "mcp__forgejo__list_action_runners_jobs",
            "mcp__forgejo__list_commit_statuses",
            "mcp__tracker__get_issue",
            "Read",
        ] {
            assert_eq!(tool(name, failed), None, "{name}");
        }
        // Text in any script, cut anywhere: nothing here indexes by byte
        // without knowing a character starts there.
        let odd = "{\"名前\":\"ビルド\",\"status\":\"failure\"} — ✗ 失敗";
        assert!(ci_report(ToolKind::Other, "get_pipeline", "{}", odd).is_some());
        for end in 0..odd.len() {
            if odd.is_char_boundary(end) {
                let _ = ci_report(ToolKind::Other, "get_pipeline", "{}", &odd[..end]);
                let _ = hidden_failure(ToolKind::Shell, "cargo test", &odd[..end]);
            }
        }
    }
}
