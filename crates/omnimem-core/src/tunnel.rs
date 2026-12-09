//! What the HTTP server and the settings panel share about OmniMem Cloud's
//! tunnel: the mark on a request that came through it, and the visitor's
//! address `cloudflared` passes on.

use std::net::IpAddr;

/// Marks a request that arrived on the tunnel's own listener, which only
/// OmniMem's `cloudflared` is told of. Its peer is a loopback address, but it
/// is somebody on the internet: never local, and its `Cf-Connecting-Ip` is
/// Cloudflare's word for who. Only the tunnel's listener ever sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThroughTunnel;

/// The header Cloudflare names the visitor in.
pub const VISITOR_HEADER: &str = "cf-connecting-ip";

/// The visitor's address from the `Cf-Connecting-Ip` values a request
/// carries: exactly one, and an IP address, or none. Believe it only on a
/// request marked [`ThroughTunnel`]; anywhere else anyone can send it.
pub fn visitor<'a>(mut values: impl Iterator<Item = &'a [u8]>) -> Option<IpAddr> {
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    std::str::from_utf8(first)
        .ok()?
        .trim()
        .parse::<IpAddr>()
        .ok()
        .map(|ip| ip.to_canonical())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_address_is_the_visitor_and_anything_else_is_nobody() {
        let one = |values: &[&str]| visitor(values.iter().map(|v| v.as_bytes()));
        assert_eq!(one(&["203.0.113.9"]), "203.0.113.9".parse().ok());
        assert_eq!(one(&[" 2001:db8::7 "]), "2001:db8::7".parse().ok());
        assert_eq!(one(&["::ffff:203.0.113.9"]), "203.0.113.9".parse().ok());
        assert_eq!(one(&[]), None);
        assert_eq!(one(&["203.0.113.9", "198.51.100.1"]), None);
        assert_eq!(one(&["203.0.113.9, 198.51.100.1"]), None);
        assert_eq!(one(&["not an address"]), None);
    }
}
