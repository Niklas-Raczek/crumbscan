//! Which addresses are public, which belong to the own network?

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use url::Host;

/// Names that cannot exist on the public internet.
///
/// The decision is deliberately based on the name and not on the IP: the owner of a domain
/// decides which IP it points to. They could switch off the protection by pointing it to
/// `127.0.0.1`.
pub(crate) fn is_local_name(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => !is_public(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => !is_public(IpAddr::V6(*ip)),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            !name.contains('.')
                || ["local", "localhost", "test", "internal", "lan", "home.arpa"]
                    .iter()
                    .any(|suffix| {
                        name.strip_suffix(suffix)
                            .is_some_and(|rest| rest.ends_with('.'))
                    })
        }
    }
}

pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local() // includes 169.254.169.254, the metadata of cloud servers
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b)) // networks of internet providers (CGNAT)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b)))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    // IPv4 addresses can be wrapped in IPv6, for example ::ffff:127.0.0.1.
    if let Some(v4) = embedded_v4(ip) {
        return is_public_v4(v4);
    }
    // Only 2000::/3 is currently assigned for public use.
    let [first, second, ..] = ip.segments();
    (0x2000..0x4000).contains(&first) && !(first == 0x2001 && second == 0x0db8)
}

fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    const MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]; // ::ffff:a.b.c.d
    const COMPATIBLE: [u8; 12] = [0; 12]; // ::a.b.c.d
    const NAT64: [u8; 12] = [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0]; // 64:ff9b::a.b.c.d

    match ip.octets() {
        [0x20, 0x02, a, b, c, d, ..] => Some(Ipv4Addr::new(a, b, c, d)), // 6to4
        [prefix @ .., a, b, c, d] if [MAPPED, COMPATIBLE, NAT64].contains(&prefix) => {
            Some(Ipv4Addr::new(a, b, c, d))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_not_public() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.17.0.1",
            "192.168.178.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} must be blocked");
        }
    }

    #[test]
    fn real_addresses_are_public() {
        for ip in ["1.1.1.1", "93.184.216.34", "172.32.0.1", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }

    #[test]
    fn local_names() {
        let local = |name: &str| is_local_name(&Host::parse(name).unwrap().as_ref_host());
        assert!(local("shop.local") && local("localhost") && local("shop") && local("[::1]"));
        assert!(local("127.0.0.1") && local("a.home.arpa"));
        assert!(!local("shop.example") && !local("mylocal.example"));
    }

    /// `Url::host` returns `Host<&str>`, but `Host::parse` returns `Host<String>`.
    trait AsRefHost {
        fn as_ref_host(&self) -> Host<&str>;
    }
    impl AsRefHost for Host<String> {
        fn as_ref_host(&self) -> Host<&str> {
            match self {
                Host::Domain(name) => Host::Domain(name),
                Host::Ipv4(ip) => Host::Ipv4(*ip),
                Host::Ipv6(ip) => Host::Ipv6(*ip),
            }
        }
    }
}
