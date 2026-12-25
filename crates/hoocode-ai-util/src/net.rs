//! Which addresses an untrusted URL may not reach (the SSRF block): plugin HTTP
//! requests and images downloaded from a provider's reply.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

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
