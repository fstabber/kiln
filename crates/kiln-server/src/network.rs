//! Where the server listens, and the routes it offers clients to reach it.
//!
//! A server may be reachable several ways at once: on the local network, over
//! Tailscale, and through addresses the configuration names, such as a VPN or
//! a public name. Clients are given every route, most preferred first, and the
//! same device credential works on each, so a client can use whichever works.

use crate::config::Config;
use crate::tailscale::Node;
use kiln_core::remote::{Route, RouteKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub struct Plan {
    /// The addresses to listen on.
    pub listen: Vec<SocketAddr>,
    /// What clients are told, most preferred first.
    pub routes: Vec<Route>,
}

/// Listen and route as `config` says, with this machine's `lan` addresses and
/// its Tailscale `node`, when it has one. `tailscale_trusted` says whether the
/// node's certificate came from Tailscale.
pub fn plan(config: &Config, lan: &[IpAddr], node: Option<&Node>, tailscale_trusted: bool) -> Plan {
    let port = config.listen.port();
    let everywhere = config.lan || config.listen.ip().is_unspecified();
    let mut listen = vec![if config.lan { SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)) } else { config.listen }];
    let mut routes = Vec::new();
    if everywhere {
        routes.extend(lan.iter().map(|ip| route(RouteKind::Lan, &ip.to_string(), port, false)));
    } else if !config.listen.ip().is_loopback() {
        let kind = if is_private(config.listen.ip()) { RouteKind::Lan } else { RouteKind::Custom };
        routes.push(route(kind, &config.listen.ip().to_string(), port, false));
    }
    if let Some(node) = node.filter(|_| config.tailscale) {
        if config.lan || config.listen.is_ipv4() && config.listen.ip().is_unspecified() {
            listen.extend(node.ips.iter().filter(|ip| ip.is_ipv6()).map(|ip| SocketAddr::new(*ip, port)));
        } else if !everywhere {
            // Tailscale's IPv6 address may not be up yet; binding waits for it.
            listen.extend(node.ips.iter().map(|ip| SocketAddr::new(*ip, port)).filter(|addr| *addr != config.listen));
        }
        routes.push(route(RouteKind::Tailscale, &node.name, port, tailscale_trusted));
    }
    for url in &config.routes {
        if !routes.iter().any(|route| route.url == *url) {
            routes.push(Route { kind: RouteKind::Custom, url: url.clone(), trusted: false });
        }
    }
    let local = if config.lan || config.listen.ip() == Ipv4Addr::UNSPECIFIED {
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    } else if config.listen.ip() == Ipv6Addr::UNSPECIFIED {
        Some(IpAddr::V6(Ipv6Addr::LOCALHOST))
    } else {
        Some(config.listen.ip()).filter(IpAddr::is_loopback)
    };
    if let Some(ip) = local {
        let local = route(RouteKind::Local, &ip.to_string(), port, false);
        if !routes.iter().any(|route| route.url == local.url) {
            routes.push(local);
        }
    }
    routes.sort_by_key(|route| {
        config.route_order.iter().position(|kind| *kind == route.kind).unwrap_or(usize::MAX)
    });
    Plan { listen, routes }
}

fn route(kind: RouteKind, host: &str, port: u16, trusted: bool) -> Route {
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    let url = if port == 443 { format!("https://{host}") } else { format!("https://{host}:{port}") };
    Route { kind, url, trusted }
}

/// Tailscale gives out addresses in 100.64.0.0/10 and fd7a:115c:a1e0::/48.
pub fn is_tailscale(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.segments()[0] & 0xfe00 == 0xfc00,
    }
}

/// Interfaces of containers and virtual machines, whose addresses other devices cannot reach.
fn is_virtual(interface: &str) -> bool {
    ["docker", "br-", "veth", "virbr", "vnet", "cni", "flannel", "podman", "lxc", "lxd", "tailscale", "zt", "wg"]
        .iter()
        .any(|prefix| interface.starts_with(prefix))
}

/// This machine's addresses on its local networks: IPv4 and not loopback,
/// link-local, Tailscale, or a container network's.
pub fn lan_addresses() -> Vec<IpAddr> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is walked while it is alive and
    // freed once with freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut entry = list;
        while !entry.is_null() {
            let ifa = &*entry;
            entry = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_flags & libc::IFF_UP as u32 == 0 {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            if is_virtual(&name) {
                continue;
            }
            if i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET {
                let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
                if !ip.is_loopback() && !ip.is_link_local() && !is_tailscale(IpAddr::V4(ip)) && !found.contains(&IpAddr::V4(ip)) {
                    found.push(IpAddr::V4(ip));
                }
            }
        }
        libc::freeifaddrs(list);
    }
    found
}

/// Whether anything but this machine can reach `addr`.
pub fn reaches_others(addr: &SocketAddr) -> bool {
    !addr.ip().is_loopback() && addr.ip() != IpAddr::V6(Ipv6Addr::LOCALHOST)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> Node {
        Node { name: "box.tail1.ts.net".into(), ips: vec!["100.64.0.7".parse().unwrap()], can_issue: true }
    }

    fn urls(plan: &Plan) -> Vec<(RouteKind, &str)> {
        plan.routes.iter().map(|r| (r.kind, r.url.as_str())).collect()
    }

    #[test]
    fn by_default_only_this_machine_is_served() {
        let config = Config::new("box".into(), "127.0.0.1:7443".parse().unwrap());
        let plan = plan(&config, &["192.168.1.20".parse().unwrap()], Some(&node()), true);
        assert_eq!(plan.listen, ["127.0.0.1:7443".parse().unwrap()]);
        assert_eq!(urls(&plan), [(RouteKind::Local, "https://127.0.0.1:7443")]);
    }

    #[test]
    fn lan_tailscale_and_configured_routes_come_in_order() {
        let mut config = Config::new("box".into(), "127.0.0.1:7443".parse().unwrap());
        config.tailscale = true;
        config.routes = vec!["https://kiln.example.com".into()];
        let tailnet = plan(&config, &[], Some(&node()), true);
        assert_eq!(tailnet.listen, ["127.0.0.1:7443".parse().unwrap(), "100.64.0.7:7443".parse().unwrap()]);
        assert_eq!(urls(&tailnet), [
            (RouteKind::Tailscale, "https://box.tail1.ts.net:7443"),
            (RouteKind::Custom, "https://kiln.example.com"),
            (RouteKind::Local, "https://127.0.0.1:7443"),
        ]);
        assert!(tailnet.routes[0].trusted && !tailnet.routes[1].trusted);

        config.lan = true;
        let everywhere = plan(&config, &["192.168.1.20".parse().unwrap()], Some(&node()), false);
        assert_eq!(everywhere.listen, ["0.0.0.0:7443".parse().unwrap()]);
        assert_eq!(everywhere.routes[0].url, "https://192.168.1.20:7443");
        assert_eq!(everywhere.routes[1].kind, RouteKind::Tailscale);
        assert!(!everywhere.routes[1].trusted);

        config.route_order = vec![RouteKind::Custom, RouteKind::Tailscale];
        let preferred = plan(&config, &["192.168.1.20".parse().unwrap()], Some(&node()), true);
        assert_eq!(
            preferred.routes.iter().map(|route| route.kind).collect::<Vec<_>>(),
            [RouteKind::Custom, RouteKind::Tailscale, RouteKind::Lan, RouteKind::Local],
        );
    }

    #[test]
    fn a_vpn_address_is_its_own_route() {
        let config = Config::new("box".into(), "10.8.0.1:7443".parse().unwrap());
        assert_eq!(urls(&plan(&config, &[], None, false)), [(RouteKind::Lan, "https://10.8.0.1:7443")]);
        let config = Config::new("box".into(), "[2001:db8::1]:443".parse().unwrap());
        assert_eq!(urls(&plan(&config, &[], None, false)), [(RouteKind::Custom, "https://[2001:db8::1]")]);
    }

    #[test]
    fn tailscale_addresses_are_recognized() {
        assert!(is_tailscale("100.100.1.2".parse().unwrap()) && is_tailscale("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!is_tailscale("100.128.0.1".parse().unwrap()) && !is_tailscale("192.168.1.2".parse().unwrap()));
        assert!(lan_addresses().iter().all(|ip| !ip.is_loopback()));
    }
}
