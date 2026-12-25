//! The sockets a node home serves on: each one node.toml or a flag names, else a free one,
//! written back into node.toml so the next start binds the same. `listen` and `halo`, which other
//! nodes reach, are free ones on every address; `http`, which serves plain HTTP, is one on this
//! computer alone.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};

use crate::{On as _, Result, Settings, Workspace};

pub fn settle_sockets(workspace: &Workspace, flags: &Settings) -> Result<(SocketAddr, SocketAddr)> {
    let kept = workspace.settings()?;
    let mut unset = String::new();
    let listen = flags.listen.or(kept.listen);
    if listen.is_none() {
        let listen = free_tcp(Ipv4Addr::UNSPECIFIED)?;
        unset.push_str(&format!("listen = \"{listen}\"\n"));
    }
    let http = match flags.http.or(kept.http) {
        Some(http) => http,
        None => {
            let http = free_tcp(Ipv4Addr::LOCALHOST)?;
            unset.push_str(&format!("http = \"{http}\"\n"));
            http
        }
    };
    let halo = match flags.halo.or(kept.halo) {
        Some(halo) => halo,
        None => {
            let halo = free_udp()?;
            unset.push_str(&format!("halo = \"{halo}\"\n"));
            halo
        }
    };
    workspace.prepend_settings(&unset)?;
    Ok((http, halo))
}

fn free_tcp(ip: Ipv4Addr) -> Result<SocketAddr> {
    Bound::bind((ip, 0))
        .and_then(|bound| bound.local_addr())
        .on(format!("a free TCP port on {ip}"))
}

fn free_udp() -> Result<SocketAddr> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|bound| bound.local_addr())
        .on("a free UDP port on 0.0.0.0")
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use super::settle_sockets;
    use crate::{Settings, Workspace};

    #[test]
    fn a_node_named_no_sockets_is_reached_on_every_address_and_serves_http_on_its_own_computer() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let settled = settle_sockets(&workspace, &Settings::default()).unwrap();
        let kept = workspace.settings().unwrap();
        let [listen, http, halo] = [kept.listen, kept.http, kept.halo].map(Option::unwrap);
        assert_eq!(listen.ip(), Ipv4Addr::UNSPECIFIED);
        assert_eq!(halo.ip(), Ipv4Addr::UNSPECIFIED);
        assert_eq!(http.ip(), Ipv4Addr::LOCALHOST);
        assert!([listen, http, halo].iter().all(|at| at.port() != 0));
        assert_eq!(settled, (http, halo));
        settle_sockets(&workspace, &Settings::default()).unwrap();
        assert_eq!(workspace.settings().unwrap(), kept);
    }

    #[test]
    fn a_node_keeps_the_listen_address_its_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(workspace.settings_file(), "listen = \"127.0.0.1:9000\"\n").unwrap();
        settle_sockets(&workspace, &Settings::default()).unwrap();
        let named: SocketAddr = "127.0.0.1:9000".parse().unwrap();
        assert_eq!(workspace.settings().unwrap().listen, Some(named));
    }
}
