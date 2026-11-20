//! Scan a file a line at a time and write each clean line, then the report.
//!
//! `scripts/scrub-wasm.sh --check` runs this natively and the same calls
//! through the .wasm in Node, and compares the two byte for byte.
//!
//! Usage: scan_lines <config.json> <file>...

use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let config = std::fs::read_to_string(
        args.next()
            .ok_or("usage: scan_lines <config.json> <file>...")?,
    )?;
    omnimem_scrub_wasm::configure(&config)?;
    let mut out = std::io::stdout().lock();
    for path in args {
        let bytes = std::fs::read(&path)?;
        for line in bytes.split(|&b| b == b'\n') {
            let clean = omnimem_scrub_wasm::scan(line).ok_or("not configured")?;
            out.write_all(clean.as_bytes())?;
            out.write_all(b"\n")?;
        }
        out.write_all(omnimem_scrub_wasm::finish().as_bytes())?;
        out.write_all(b"\n")?;
    }
    Ok(())
}
