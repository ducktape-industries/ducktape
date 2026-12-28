//! What two linked keys say below the lanes: where each is reached, the same passed on for a key
//! they do not share a link with (`reply` asks for one answer, `proof` is the asker's admission,
//! opaque here) or word that it holds no link or turned the asker down; lane ids; where a link
//! sees it; the proof a key gives the one it linked in to, empty where it has none and asks to be
//! looked up again, so that one tells it where it is.

use std::io;
use std::net::SocketAddr;

use abi::role::halo::MAX_NAME;
use borsh::{BorshDeserialize, BorshSerialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::LaneId;

pub(crate) const VERSION: u8 = 0;

const LANE_IDS: usize = LaneId::MAX as usize + 1;
const LANE_SAID: usize = size_of::<u32>() + MAX_NAME + size_of::<LaneId>();

pub(crate) const SAID_BYTES: usize = 1 + size_of::<u32>() + LANE_IDS * LANE_SAID;

#[derive(Clone, Debug, PartialEq, Eq, Hash, BorshSerialize, BorshDeserialize)]
pub(crate) enum Said {
    Mine {
        addrs: Vec<String>,
    },
    Introduce {
        to: Vec<u8>,
        addrs: Vec<String>,
        reply: bool,
    },
    Introduced {
        from: Vec<u8>,
        addrs: Vec<String>,
        reply: bool,
    },
    Lanes {
        lanes: Vec<(String, u8)>,
    },
    Seen {
        addr: String,
    },
    IntroduceProven {
        to: Vec<u8>,
        addrs: Vec<String>,
        reply: bool,
        proof: Vec<u8>,
    },
    IntroducedProven {
        from: Vec<u8>,
        addrs: Vec<String>,
        reply: bool,
        proof: Vec<u8>,
    },
    Unlinked {
        to: Vec<u8>,
    },
    Decline {
        to: Vec<u8>,
    },
    Declined {
        from: Vec<u8>,
    },
    Proven {
        proof: Vec<u8>,
    },
}

/// Where a key says it is reached: the UDP addresses it is dialed at and the web address it is relayed at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) udp: Vec<SocketAddr>,
    pub(crate) web: Option<String>,
}

impl Place {
    pub(crate) fn read(written: &[String]) -> Place {
        Place {
            udp: read_addrs(written),
            web: written.iter().find(|at| relays(at)).cloned(),
        }
    }

    pub(crate) fn written(&self) -> Vec<String> {
        let mut text = written(&self.udp);
        text.extend(self.web.clone());
        text
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.udp.is_empty() && self.web.is_none()
    }
}

impl From<Vec<SocketAddr>> for Place {
    fn from(udp: Vec<SocketAddr>) -> Place {
        Place { udp, web: None }
    }
}

fn relays(at: &str) -> bool {
    ["wss://", "ws://"]
        .iter()
        .any(|scheme| at.starts_with(scheme))
}

pub(crate) fn read_addrs(written: &[String]) -> Vec<SocketAddr> {
    written
        .iter()
        .filter_map(|at| at.parse::<SocketAddr>().ok())
        .filter(|at| !at.ip().is_loopback() && !at.ip().is_unspecified())
        .collect()
}

pub(crate) fn written(addrs: &[SocketAddr]) -> Vec<String> {
    addrs.iter().map(ToString::to_string).collect()
}

fn carried(len: usize) -> io::Result<()> {
    if len > SAID_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a message of {len} bytes, past the {SAID_BYTES} two linked keys say at once"),
        ));
    }
    Ok(())
}

pub(crate) async fn write<S: AsyncWrite + Unpin>(stream: &mut S, said: &Said) -> io::Result<()> {
    let body = borsh::to_vec(said)?;
    carried(body.len())?;
    let len = u32::try_from(body.len()).map_err(io::Error::other)?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&body).await
}

pub(crate) async fn read<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Option<Said>> {
    loop {
        let Some(body) = read_body(stream).await? else {
            return Ok(None);
        };
        match borsh::from_slice(&body) {
            Ok(said) => return Ok(Some(said)),
            Err(error) => tracing::debug!(
                target: "ducktape::halo",
                event = "halo_said_unread",
                %error,
                "a linked key said something this node does not read; it skips it"
            ),
        }
    }
}

async fn read_body<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match stream.read_exact(&mut len).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = usize::try_from(u32::from_le_bytes(len)).map_err(io::Error::other)?;
    carried(len)?;
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_message_reads_back_as_written_and_a_cut_one_is_refused() {
        let said = [
            Said::Mine {
                addrs: vec!["203.0.113.7:9100".into()],
            },
            Said::Introduce {
                to: vec![7; 32],
                addrs: vec!["198.51.100.2:4433".into()],
                reply: true,
            },
            Said::Introduced {
                from: vec![9; 32],
                addrs: Vec::new(),
                reply: false,
            },
            Said::Lanes {
                lanes: vec![("ducktape/live".into(), 3)],
            },
            Said::Seen {
                addr: "203.0.113.7:40000".into(),
            },
            Said::Unlinked { to: vec![5; 32] },
            Said::Decline { to: vec![6; 32] },
            Said::Declined { from: vec![8; 32] },
            Said::Proven { proof: vec![4; 8] },
        ];
        let mut wire = Vec::new();
        for one in &said {
            write(&mut wire, one).await.unwrap();
        }
        let mut reading = wire.as_slice();
        for one in &said {
            assert_eq!(read(&mut reading).await.unwrap().as_ref(), Some(one));
        }
        assert_eq!(read(&mut reading).await.unwrap(), None);
        let cut = &wire[..wire.len() - 1];
        let mut reading = cut;
        for _ in 0..said.len() - 1 {
            read(&mut reading).await.unwrap();
        }
        let refused = read(&mut reading).await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn a_message_this_node_does_not_read_is_skipped_and_the_next_read() {
        let unknown = [u8::MAX, 1, 2, 3];
        let mut wire = u32::try_from(unknown.len()).unwrap().to_le_bytes().to_vec();
        wire.extend_from_slice(&unknown);
        let next = Said::Lanes {
            lanes: vec![("ducktape/egress".into(), 9)],
        };
        write(&mut wire, &next).await.unwrap();
        let mut reading = wire.as_slice();
        assert_eq!(read(&mut reading).await.unwrap(), Some(next));
        assert_eq!(read(&mut reading).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_whole_lane_table_is_said_and_one_byte_more_is_refused_on_its_length_alone() {
        let named = |id: LaneId| (format!("{id:0>MAX_NAME$}"), id);
        let table = Said::Lanes {
            lanes: (0..=LaneId::MAX).map(named).collect(),
        };
        let mut wire = Vec::new();
        write(&mut wire, &table).await.unwrap();
        assert_eq!(wire.len(), size_of::<u32>() + SAID_BYTES);
        assert_eq!(read(&mut wire.as_slice()).await.unwrap(), Some(table));
        let past = u32::try_from(SAID_BYTES + 1).unwrap().to_le_bytes();
        let refused = read(&mut past.as_slice()).await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        let longer = Said::Seen {
            addr: "9".repeat(SAID_BYTES),
        };
        let refused = write(&mut Vec::new(), &longer).await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn addresses_read_back_as_written_and_a_wrong_loopback_or_unspecified_one_is_left_out() {
        let addrs: Vec<SocketAddr> = vec![
            "203.0.113.7:9100".parse().unwrap(),
            "[2001:db8::1]:9100".parse().unwrap(),
            "192.168.1.7:9100".parse().unwrap(),
        ];
        let mut text = written(&addrs);
        for left_out in [
            "not an address",
            "127.0.0.1:9100",
            "0.0.0.0:9100",
            "[::1]:9100",
            "[::]:9100",
        ] {
            text.push(left_out.into());
        }
        assert_eq!(read_addrs(&text), addrs);
    }

    #[test]
    fn a_web_address_reads_back_beside_the_udp_ones_and_a_build_that_knows_none_passes_over_it() {
        let udp: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let place = Place {
            udp: udp.clone(),
            web: Some("wss://node.example:443".into()),
        };
        assert_eq!(Place::read(&place.written()), place);
        assert_eq!(read_addrs(&place.written()), udp);
        let alone = Place {
            udp: Vec::new(),
            ..place
        };
        assert!(!alone.is_empty());
        assert_eq!(Place::read(&alone.written()), alone);
        assert!(Place::read(&["node.example".into()]).is_empty());
    }
}
