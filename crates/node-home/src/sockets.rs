//! The sockets a node home serves on: each one node.toml or a flag names, else a free one,
//! written back into node.toml so the next start binds the same.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};

use crate::{On as _, Result, Settings, Workspace};

pub fn settle_sockets(workspace: &Workspace, flags: &Settings) -> Result<(SocketAddr, SocketAddr)> {
    let kept = workspace.settings()?;
    let mut unset = String::new();
    let listen = flags.listen.or(kept.listen);
    if listen.is_none() {
        let port = free_tcp()?.port();
        unset.push_str(&format!("listen = \"127.0.0.1:{port}\"\n"));
    }
    let http = match flags.http.or(kept.http) {
        Some(http) => http,
        None => {
            let http = free_tcp()?;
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

fn free_tcp() -> Result<SocketAddr> {
    Bound::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|bound| bound.local_addr())
        .on("a free TCP port on 127.0.0.1")
}

fn free_udp() -> Result<SocketAddr> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|bound| bound.local_addr())
        .on("a free UDP port on 0.0.0.0")
}
