//! `omnimem healthcheck` against a stand-in for the server: a listener on a
//! spare loopback port that answers one request the way the test says.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("omnimem-cli-health-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.env"), "").unwrap();
        Self(dir)
    }

    /// The check as the service's own health probe runs it: no database
    /// named, and the server's settings in the environment.
    fn healthcheck(&self, port: u16, env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_omnimem"));
        command
            .env("OMNIMEM_ENV_FILE", self.0.join("empty.env"))
            .env("HOME", &self.0)
            .env("MCP_PORT", port.to_string())
            .env("NO_COLOR", "1");
        for name in [
            "OMNIMEM_DB",
            "OMNIMEM_LOG",
            "MCP_HOST",
            "MCP_AUTH_TOKEN",
            "MCP_TLS_CERT",
            "MCP_TLS_KEY",
            "MCP_ACME_DOMAIN",
            "OAUTH_ENABLED",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command.arg("healthcheck").output().unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Listen on a spare loopback port and answer the first request with
/// `status` and `body`. Returns the port and, once it has been asked, the
/// request's head.
fn answering(status: &'static str, body: &'static str) -> (u16, Receiver<String>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (asked, request) = channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = asked.send(String::from_utf8_lossy(&head).into_owned());
    });
    (port, request)
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_server_that_answers_ok_is_healthy_and_is_sent_no_credentials() {
    let scratch = Scratch::new("ok");
    let (port, request) = answering("200 OK", r#"{"status":"ok"}"#);
    let out = scratch.healthcheck(port, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(out.stdout.is_empty());
    let head = request.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(head.starts_with("GET /healthz HTTP/1.1\r\n"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("\r\nhost: localhost\r\n"),
        "{head}"
    );

    // Bound to every interface behind a token, it is this machine that is
    // asked, and the token stays at home.
    let (port, request) = answering("200 OK", r#"{"status":"ok"}"#);
    let out = scratch.healthcheck(
        port,
        &[
            ("MCP_HOST", "0.0.0.0"),
            ("MCP_AUTH_TOKEN", "a-made-up-token-for-the-test"),
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let head = request.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(
        !head.to_ascii_lowercase().contains("authorization"),
        "{head}"
    );
    assert!(!head.contains("a-made-up-token-for-the-test"), "{head}");
}

#[test]
fn a_server_that_answers_anything_else_is_not() {
    let scratch = Scratch::new("unwell");
    let (port, _request) = answering("503 Service Unavailable", r#"{"status":"ok"}"#);
    let out = scratch.healthcheck(port, &[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("/healthz returned 503"),
        "{}",
        stderr(&out)
    );

    let (port, _request) = answering("200 OK", r#"{"status":"starting"}"#);
    let out = scratch.healthcheck(port, &[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("/healthz did not report ok"),
        "{}",
        stderr(&out)
    );

    let (port, _request) = answering("200 OK", "not JSON at all");
    assert!(!scratch.healthcheck(port, &[]).status.success());
}

#[test]
fn no_server_is_not_healthy_and_a_refused_configuration_is_not_probed() {
    let scratch = Scratch::new("down");
    // A port nothing listens on: taken, then given back.
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = scratch.healthcheck(port, &[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("requesting /healthz"),
        "{}",
        stderr(&out)
    );

    // What `serve` would refuse to start with, the check refuses too, before
    // it asks anything.
    let (port, request) = answering("200 OK", r#"{"status":"ok"}"#);
    let out = scratch.healthcheck(port, &[("MCP_HOST", "0.0.0.0")]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("refusing to start: MCP_HOST=0.0.0.0 is not loopback"),
        "{}",
        stderr(&out)
    );
    assert!(
        request.recv_timeout(Duration::from_millis(200)).is_err(),
        "it asked anyway"
    );
}
