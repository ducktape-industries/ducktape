//! The network this computer is on: its own address there, and where its router is asked for a port.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

const SEARCHED: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);

const PCP: u16 = 5351;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Here {
    pub(crate) own: Ipv4Addr,
    pub(crate) upnp: SocketAddr,
    pub(crate) pcp: Option<SocketAddr>,
}

impl Here {
    pub(crate) async fn now() -> Option<Here> {
        let [out, _] = routes::ELSEWHERE;
        let IpAddr::V4(own) = routes::leaves(Ipv4Addr::UNSPECIFIED.into(), out)? else {
            return None;
        };
        let router = router().await;
        Some(Here {
            own,
            upnp: SEARCHED,
            pcp: router.map(|router| SocketAddr::new(router.into(), PCP)),
        })
    }
}

#[cfg(target_os = "linux")]
async fn router() -> Option<Ipv4Addr> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    in_proc_net_route(&table)
}

#[cfg(target_os = "macos")]
async fn router() -> Option<Ipv4Addr> {
    let mut route = tokio::process::Command::new("/sbin/route");
    let said = route.args(["-n", "get", "default"]).output().await.ok()?;
    said_by_route(&String::from_utf8_lossy(&said.stdout))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn router() -> Option<Ipv4Addr> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn in_proc_net_route(table: &str) -> Option<Ipv4Addr> {
    let default = |line: &str| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let [_, to, router, _, _, _, metric, mask, ..] = columns[..] else {
            return None;
        };
        let everywhere = to == "00000000" && mask == "00000000";
        let router = u32::from_str_radix(router, 16).ok()?;
        let router = Ipv4Addr::from(router.to_ne_bytes());
        let metric: u32 = metric.parse().ok()?;
        (everywhere && !router.is_unspecified()).then_some((metric, router))
    };
    let (_, router) = table.lines().filter_map(default).min()?;
    Some(router)
}

#[cfg(any(target_os = "macos", test))]
fn said_by_route(said: &str) -> Option<Ipv4Addr> {
    let router = |line: &str| line.trim().strip_prefix("gateway:")?.trim().parse().ok();
    said.lines().find_map(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_router_is_the_one_of_the_default_route_the_system_prefers() {
        let router = Ipv4Addr::new(192, 168, 0, 1);
        let written = |ip: Ipv4Addr| format!("{:08X}", u32::from_ne_bytes(ip.octets()));
        let (near, far) = (written(router), written(Ipv4Addr::new(10, 0, 0, 1)));
        let table = format!(
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
             docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
             tun0\t00000000\t00000000\t0001\t0\t0\t50\t00000000\t0\t0\t0\n\
             eth1\t00000000\t{far}\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
             eth0\t00000000\t{near}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
        );
        assert_eq!(in_proc_net_route(&table), Some(router));
        assert_eq!(in_proc_net_route("Iface\tDestination\n"), None);
    }

    #[test]
    fn a_mac_names_the_router_of_its_default_route() {
        let said = "   route to: default\ndestination: default\n       mask: default\n    \
                    gateway: 192.168.0.1\n  interface: en0\n";
        assert_eq!(said_by_route(said), Some(Ipv4Addr::new(192, 168, 0, 1)));
        let tunnel = "   route to: default\n  interface: utun4\n";
        assert_eq!(said_by_route(tunnel), None);
    }
}
