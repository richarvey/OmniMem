use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use omnimem_mcp::ServerConfig;

pub fn run() -> Result<()> {
    let config = ServerConfig::from_env();
    config.validate()?;
    let bound = (config.host.as_str(), config.port)
        .to_socket_addrs()?
        .find_map(|addr| {
            let ip = match addr.ip() {
                IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            // Only probe this machine. A bind to a particular interface is
            // reachable there rather than on loopback.
            (ip.is_loopback() || UdpSocket::bind((ip, 0)).is_ok())
                .then_some(SocketAddr::new(ip, addr.port()))
        })
        .ok_or_else(|| anyhow!("MCP_HOST has no local address"))?;
    // The check is local and sends no credentials. The public certificate
    // need not cover this IP, and staging and private CAs work here too.
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(3))
        .build()?;
    let response = client
        .get(format!("{}://{bound}/healthz", config.scheme()))
        .header("Host", "localhost")
        .send()
        .context("requesting /healthz")?;
    ensure!(
        response.status() == 200,
        "/healthz returned {}",
        response.status()
    );
    let body: serde_json::Value = serde_json::from_reader(response.take(1024))?;
    ensure!(body["status"] == "ok", "/healthz did not report ok");
    Ok(())
}
