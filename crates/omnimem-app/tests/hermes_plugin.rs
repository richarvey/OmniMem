//! The Hermes memory provider plugin's own tests (`hermes_plugin_test.py`),
//! run with the machine's Python. Hermes is Python, so a machine without it
//! has no plugin to test, and says so rather than failing.

use std::path::Path;
use std::process::Command;

#[test]
fn the_hermes_plugin_passes_its_python_tests() {
    let test = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hermes_plugin_test.py");
    let run = match Command::new("python3")
        .arg("-I")
        .arg(&test)
        .arg("-v")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
    {
        Ok(run) => run,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("no python3 here, so the Hermes plugin's tests weren't run");
            return;
        }
        Err(e) => panic!("running python3: {e}"),
    };
    assert!(
        run.status.success(),
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}
