//! Which addresses an untrusted URL may not reach (the SSRF block): plugin HTTP
//! requests and images downloaded from a provider's reply.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;

/// Why `ip` may not be reached, or `None` when it is a public address.
pub fn blocked_reason(ip: IpAddr, allow_loopback: bool) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4, allow_loopback),
        IpAddr::V6(v6) => blocked_v6(v6, allow_loopback),
    }
}

fn blocked_v4(ip: Ipv4Addr, allow_loopback: bool) -> Option<&'static str> {
    let [a, b, c, _] = ip.octets();
    if a == 127 {
        return if allow_loopback {
            None
        } else {
            Some("loopback")
        };
    }
    if ip.is_broadcast() {
        return Some("broadcast");
    }
    if ip.is_unspecified() || a == 0 {
        return Some("unspecified or 0.0.0.0/8");
    }
    if a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) {
        return Some("private");
    }
    if a == 169 && b == 254 {
        return Some("link-local");
    }
    if a == 100 && (64..=127).contains(&b) {
        return Some("carrier-grade NAT");
    }
    if (a, b, c) == (192, 0, 2) || (a, b, c) == (198, 51, 100) || (a, b, c) == (203, 0, 113) {
        return Some("documentation");
    }
    if (a, b, c) == (192, 0, 0) {
        return Some("IETF protocol assignments");
    }
    if (a, b, c) == (192, 88, 99) {
        return Some("6to4 relay anycast");
    }
    if a == 198 && (b == 18 || b == 19) {
        return Some("benchmarking");
    }
    if ip.is_multicast() {
        return Some("multicast");
    }
    if a >= 240 {
        return Some("reserved");
    }
    None
}

fn blocked_v6(ip: Ipv6Addr, allow_loopback: bool) -> Option<&'static str> {
    if ip == Ipv6Addr::LOCALHOST {
        return if allow_loopback {
            None
        } else {
            Some("loopback")
        };
    }
    // IPv4-mapped (::ffff:a.b.c.d) and IPv4-compatible (::a.b.c.d) addresses
    // are checked as the IPv4 address they carry.
    if let Some(v4) = ip.to_ipv4() {
        return blocked_v4(v4, allow_loopback);
    }
    if ip.is_unspecified() {
        return Some("unspecified");
    }
    let s = ip.segments();
    let o = ip.octets();
    if s[0] & 0xffc0 == 0xfe80 {
        return Some("link-local");
    }
    if s[0] & 0xffc0 == 0xfec0 {
        return Some("site-local");
    }
    if s[0] & 0xfe00 == 0xfc00 {
        return Some("unique-local");
    }
    if ip.is_multicast() {
        return Some("multicast");
    }
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return Some("documentation");
    }
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052): IPv4 in the last 32 bits.
    if o[0..12] == [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0] {
        let v4 = Ipv4Addr::new(o[12], o[13], o[14], o[15]);
        return blocked_v4(v4, allow_loopback).map(|_| "NAT64 of a blocked IPv4 address");
    }
    // NAT64 local-use prefix 64:ff9b:1::/48 (RFC 8215): IPv4 in bits 48-63 and
    // 72-87, with the reserved u octet (bits 64-71) between them.
    if o[0..6] == [0, 0x64, 0xff, 0x9b, 0, 1] {
        let v4 = Ipv4Addr::new(o[6], o[7], o[9], o[10]);
        return blocked_v4(v4, allow_loopback).map(|_| "NAT64 of a blocked IPv4 address");
    }
    // 6to4 2002::/16 (RFC 3056): IPv4 in bits 16-48.
    if s[0] == 0x2002 {
        let v4 = Ipv4Addr::new(o[2], o[3], o[4], o[5]);
        return blocked_v4(v4, allow_loopback).map(|_| "6to4 of a blocked IPv4 address");
    }
    // Teredo 2001::/32 (RFC 4380): tunnelled addresses are not checked, so the
    // whole prefix is blocked.
    if s[0] == 0x2001 && s[1] == 0 {
        return Some("Teredo");
    }
    // Discard-only 100::/64 (RFC 6666).
    if s[..4] == [0x0100, 0, 0, 0] {
        return Some("discard-only");
    }
    None
}

/// The scheme, host and port of a request target, checked to be http or https.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The host without IPv6 brackets.
    pub host: String,
    pub port: u16,
}

/// The check before the gate. A literal IP host is checked against the block;
/// a host name passes, because it cannot be checked without resolving it.
pub fn check_literal(target: &Target, allow_loopback: bool) -> Result<(), String> {
    match target.host.parse::<IpAddr>() {
        Ok(ip) => match blocked_reason(ip, allow_loopback) {
            Some(reason) => Err(format!("{} is {reason}", target.host)),
            None => Ok(()),
        },
        Err(_) => Ok(()),
    }
}

/// Resolves a host name to socket addresses. A type so tests can count lookups.
pub type Resolver = dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync;

/// A shared [`Resolver`].
pub type Resolve = Arc<Resolver>;

/// The resolver that asks the operating system.
pub fn system_resolver() -> Resolve {
    Arc::new(|host: &str, port: u16| -> io::Result<Vec<SocketAddr>> {
        Ok((host, port).to_socket_addrs()?.collect())
    })
}

/// Why [`resolve_and_check`] refused a target. A plugin sees the same error for both; the
/// variant only names the reason.
#[derive(Debug, PartialEq, Eq)]
pub enum CheckError {
    /// The host did not resolve (or resolved to nothing).
    Dns(String),
    /// The host resolved to an address the block refuses.
    Blocked(String),
}

/// Resolve `target` through `resolve` and check every address. `Ok` returns the
/// checked addresses, which the send connects to. A literal IP host is not
/// resolved. Blocks on DNS, so call it on a blocking thread.
///
/// `allow_loopback` lets 127.0.0.0/8 and ::1 through. It is for tests only.
pub fn resolve_and_check(
    target: &Target,
    allow_loopback: bool,
    resolve: &Resolver,
) -> Result<Vec<SocketAddr>, CheckError> {
    let addrs = match target.host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, target.port)],
        Err(_) => resolve(&target.host, target.port)
            .map_err(|e| CheckError::Dns(format!("cannot resolve {}: {e}", target.host)))?,
    };
    if addrs.is_empty() {
        return Err(CheckError::Dns(format!(
            "{} resolves to no address",
            target.host
        )));
    }
    for addr in &addrs {
        if let Some(reason) = blocked_reason(addr.ip(), allow_loopback) {
            return Err(CheckError::Blocked(format!(
                "{} resolves to {} ({reason})",
                target.host,
                addr.ip()
            )));
        }
    }
    Ok(addrs)
}
