//! `scripts/wireguard-check.sh` runs this against a real WireGuard server:
//! bring the tunnel in a config file up, listen on its address, answer one
//! connection made down the tunnel, and say what `wg` says of the peer.
//!
//!     tunnel <config file> <port>

use std::io::Write as _;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::{Duration, Instant};

use omnimem_wireguard::{RealRunner, Tunnel, preflight};

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let conf = args.next().ok_or("usage: tunnel <config file> <port>")?;
    let port: u16 = args
        .next()
        .and_then(|p| p.parse().ok())
        .ok_or("usage: tunnel <config file> <port>")?;
    preflight()?;
    let tunnel = Tunnel::start(conf.as_ref(), Arc::new(RealRunner))?;
    let addr = SocketAddr::new(tunnel.address(), port);
    let listener = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    println!("up: {} listening on {addr}", tunnel.iface());

    let deadline = Instant::now() + Duration::from_secs(60);
    let mut answered = false;
    while Instant::now() < deadline {
        if let Ok((mut stream, peer)) = listener.accept() {
            let _ = stream.write_all(b"hello down the tunnel\n");
            println!("answered {}", peer.ip());
            answered = true;
        }
        let status = tunnel.status()?;
        if answered && status.connected() {
            let peer = &status.peers[0];
            println!(
                "connected: handshake {}s ago, {} B in, {} B out",
                peer.handshake_age.unwrap_or_default(),
                peer.rx,
                peer.tx
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("nothing came down the tunnel within a minute".to_owned())
}
