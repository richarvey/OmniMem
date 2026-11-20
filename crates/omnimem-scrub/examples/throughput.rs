//! How fast the gate scans: `cargo run --release -p omnimem-scrub --example throughput [file]`.
//!
//! With no file it scans its own test corpora repeated to about 4 MB, a line
//! a segment. Prints sizes and times only, never text.

use std::io::Write;
use std::time::Instant;

use omnimem_scrub::{KnownSecrets, RawText, Scrubber};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = match std::env::args().nth(1) {
        Some(path) => String::from_utf8_lossy(&std::fs::read(path)?).into_owned(),
        None => {
            let base = concat!(
                include_str!("../tests/corpus/ordinary.txt"),
                include_str!("../tests/corpus/secrets.txt")
            );
            base.repeat(4_000_000 / base.len())
        }
    };
    let mut out = std::io::stdout().lock();
    for known_secrets in [0usize, 4] {
        let mut known = KnownSecrets::new(b"throughput".to_vec());
        for i in 0..known_secrets {
            known.add(
                "k",
                &format!("registered-secret-number-{i}{}", "x".repeat(i)),
            );
        }
        let started = Instant::now();
        let gate = Scrubber::builder()
            .placeholder_key([2; 32])
            .known_secrets(known)
            .build()?;
        let built = started.elapsed();
        let started = Instant::now();
        let mut session = gate.session();
        let mut clean_bytes = 0;
        for line in text.lines() {
            clean_bytes += session.scan(&RawText::from(line)).len();
        }
        let took = started.elapsed();
        let report = session.finish();
        writeln!(
            out,
            "{known_secrets} registered secrets: built in {built:.0?}; {:.1} MB in {took:.2?} ({:.1} MB/s), {} segments, {} findings, {clean_bytes} bytes out",
            text.len() as f64 / 1e6,
            text.len() as f64 / 1e6 / took.as_secs_f64(),
            report.segments,
            report.total(),
        )?;
    }
    Ok(())
}
