//! Whose computer a host is, by its name or address in a URL. An address is read and judged as Python's ipaddress
//! module does (the IANA registries' blocks that are not the internet's, as Python 3.12 lists them), so the core
//! decides the same as Python's kalino/base/hosts.py.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What a home network ends its own names in.
pub const HOME: &[&str] = &[".local", ".lan", ".home.arpa"];

/// This computer.
pub fn here(host: &str) -> bool {
    match address(host) {
        Some(IpAddr::V4(a)) => a.octets()[0] == 127,
        Some(IpAddr::V6(a)) => a == Ipv6Addr::LOCALHOST,
        None => host == "localhost",
    }
}

/// This computer, or one on the user's own network: by an address that is not the internet's, or by a name with no
/// domain, or a home network's.
pub fn nearby(host: &str) -> bool {
    match address(host) {
        Some(a) => !global(a),
        None => !host.is_empty() && (!host.contains('.') || HOME.iter().any(|h| host.ends_with(h))),
    }
}

/// An address as ipaddress.ip_address reads it: IPv4's four numbers, or IPv6, which may name its zone after a %.
fn address(host: &str) -> Option<IpAddr> {
    if let Ok(a) = host.parse::<Ipv4Addr>() {
        return Some(IpAddr::V4(a));
    }
    let (a, zone) = host.split_once('%').unwrap_or((host, ""));
    if host.contains('%') && (zone.is_empty() || zone.contains('%')) {
        return None;
    }
    a.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

/// Blocks of addresses as (address, prefix length).
type Blocks<T> = &'static [(T, u32)];

const V4_PRIVATE: Blocks<[u8; 4]> = &[([0, 0, 0, 0], 8), ([10, 0, 0, 0], 8), ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16), ([172, 16, 0, 0], 12), ([192, 0, 0, 0], 24), ([192, 0, 0, 170], 31), ([192, 0, 2, 0], 24),
    ([192, 168, 0, 0], 16), ([198, 18, 0, 0], 15), ([198, 51, 100, 0], 24), ([203, 0, 113, 0], 24), ([240, 0, 0, 0], 4),
    ([255, 255, 255, 255], 32)];
const V4_PRIVATE_BUT: Blocks<[u8; 4]> = &[([192, 0, 0, 9], 32), ([192, 0, 0, 10], 32)];
/// Shared address space: neither private nor global.
const V4_SHARED: ([u8; 4], u32) = ([100, 64, 0, 0], 10);
const V6_PRIVATE: Blocks<[u16; 8]> = &[([0, 0, 0, 0, 0, 0, 0, 1], 128), ([0; 8], 128), ([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),
    ([0x64, 0xff9b, 1, 0, 0, 0, 0, 0], 48), ([0x100, 0, 0, 0, 0, 0, 0, 0], 64), ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),
    ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0], 32), ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16), ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10)];
const V6_PRIVATE_BUT: Blocks<[u16; 8]> = &[([0x2001, 1, 0, 0, 0, 0, 0, 1], 128), ([0x2001, 1, 0, 0, 0, 0, 0, 2], 128),
    ([0x2001, 3, 0, 0, 0, 0, 0, 0], 32), ([0x2001, 4, 0x112, 0, 0, 0, 0, 0], 48), ([0x2001, 0x20, 0, 0, 0, 0, 0, 0], 28),
    ([0x2001, 0x30, 0, 0, 0, 0, 0, 0], 28)];

fn within(a: u128, bits: u32, (start, prefix): (u128, u32)) -> bool {
    prefix == 0 || (a ^ start) >> (bits - prefix) == 0
}

fn v4_in(a: Ipv4Addr, blocks: Blocks<[u8; 4]>) -> bool {
    blocks.iter().any(|(s, p)| within(u32::from(a) as u128, 32, (u32::from(Ipv4Addr::from(*s)) as u128, *p)))
}

fn v4_private(a: Ipv4Addr) -> bool {
    v4_in(a, V4_PRIVATE) && !v4_in(a, V4_PRIVATE_BUT)
}

/// Whether the internet can reach the address: ipaddress's is_global. An IPv4 address written as IPv6
/// (::ffff:a.b.c.d) is judged as the IPv4 one is private, as Python does.
fn global(a: IpAddr) -> bool {
    match a {
        IpAddr::V4(a) => !v4_in(a, &[V4_SHARED]) && !v4_private(a),
        IpAddr::V6(a) => {
            if let Some(v4) = mapped(a) {
                return !v4_private(v4);
            }
            let v6_in = |blocks: Blocks<[u16; 8]>| {
                blocks.iter().any(|(s, p)| within(u128::from(a), 128, (u128::from(Ipv6Addr::from(*s)), *p)))
            };
            !(v6_in(V6_PRIVATE) && !v6_in(V6_PRIVATE_BUT))
        }
    }
}

/// The IPv4 address an IPv6 one stands for, ::ffff:a.b.c.d.
fn mapped(a: Ipv6Addr) -> Option<Ipv4Addr> {
    let n = u128::from(a);
    (n >> 32 == 0xffff).then(|| Ipv4Addr::from(n as u32))
}
