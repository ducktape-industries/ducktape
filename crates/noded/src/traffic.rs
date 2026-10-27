//! Node traffic snapshots preserve producer lifetimes, bounded pages and distinct peer paths.
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;

use abi::{Refusal, reason};

use crate::wire::traffic::{
    Ask, BlobTransfers, EgressCounts, EgressPage, EgressRow, HaloCounts, HaloKey, HaloPage,
    HaloRow, HttpCounts, Page, Peer, PeerPage, PeerPath, TransferCounts,
};
use crate::{Context, Daemon, Result};

impl From<halo::Traffic> for HaloCounts {
    fn from(value: halo::Traffic) -> Self {
        Self {
            bytes_received: value.bytes_received,
            bytes_sent: value.bytes_sent,
            streams_opened: value.streams_opened,
            streams_active: value.streams_active,
            datagrams_received: value.datagrams_received,
            datagrams_sent: value.datagrams_sent,
            open_failures: value.open_failures,
            read_failures: value.read_failures,
            write_failures: value.write_failures,
            datagram_failures: value.datagram_failures,
            datagrams_dropped: value.datagrams_dropped,
        }
    }
}

impl From<blob::service::TransferCounts> for TransferCounts {
    fn from(value: blob::service::TransferCounts) -> Self {
        Self {
            started: value.started,
            in_flight: value.in_flight,
            completed: value.completed,
            unserved: value.unserved,
            failed: value.failed,
            superseded: value.superseded,
            cancelled: value.cancelled,
        }
    }
}

impl From<crate::HttpTraffic> for HttpCounts {
    fn from(value: crate::HttpTraffic) -> Self {
        Self {
            requests: value.requests,
            in_flight: value.in_flight,
            response_heads: value.response_heads,
            client_errors: value.client_errors,
            server_errors: value.server_errors,
            completed: value.completed,
            body_errors: value.body_errors,
            cancelled: value.cancelled,
        }
    }
}

impl From<crate::EgressTraffic> for EgressCounts {
    fn from(value: crate::EgressTraffic) -> Self {
        Self {
            requests: value.requests,
            in_flight: value.in_flight,
            response_heads: value.response_heads,
            completed: value.completed,
            failed: value.failed,
            cancelled: value.cancelled,
            client_errors: value.client_errors,
            server_errors: value.server_errors,
            bytes_sent: value.bytes_sent,
            bytes_received: value.bytes_received,
        }
    }
}

impl From<halo::TrafficKey> for HaloKey {
    fn from(value: halo::TrafficKey) -> Self {
        HaloKey {
            lane: value.lane,
            peer: value.peer.as_ref().to_vec(),
        }
    }
}

fn cursor(value: Option<HaloKey>) -> std::result::Result<Option<halo::TrafficKey>, Refusal> {
    value
        .map(|value| {
            let peer = PublicKey::decode(value.peer.as_slice()).map_err(|error| {
                Refusal::new(
                    reason::INVALID_INPUT,
                    format!("halo_after peer is not an ed25519 key: {error}"),
                )
            })?;
            Ok(halo::TrafficKey {
                lane: value.lane,
                peer,
            })
        })
        .transpose()
}

fn peers(
    members: Vec<crate::wire::PeerStatus>,
    after: Option<&[u8]>,
    limit: usize,
    halo: &halo::Halo,
) -> PeerPage {
    let mut page = PeerPage {
        total: members.len() as u64,
        rows: Vec::new(),
        next: None,
    };
    if limit == 0 {
        return page;
    }
    let mut rows = members
        .into_iter()
        .filter(|row| after.is_none_or(|after| row.key.as_slice() > after));
    page.rows = rows
        .by_ref()
        .take(limit)
        .map(|status| {
            let local = status.key.as_slice() == halo.me().as_ref();
            let paths = PublicKey::decode(status.key.as_slice()).ok().map(|key| {
                halo.paths(&key)
                    .into_iter()
                    .map(|path| match path {
                        halo::Path::Direct => PeerPath::Direct,
                        halo::Path::Relayed => PeerPath::Relayed,
                    })
                    .collect()
            });
            Peer {
                status,
                local,
                paths,
            }
        })
        .collect();
    if rows.next().is_some() {
        page.next = page.rows.last().map(|row| row.status.key.clone());
    }
    page
}

impl<E: Context> Daemon<E> {
    pub async fn traffic(&self, ask: Ask) -> Result<std::result::Result<Page, Refusal>> {
        let Ask {
            halo_after,
            peer_after,
            egress_after,
            halo_limit,
            peer_limit,
            egress_limit,
        } = ask;
        let after = match cursor(halo_after) {
            Ok(after) => after,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let network = self.network().await?;
        let observed = self
            .halo
            .plane()
            .traffic(after.as_ref(), halo_limit as usize);
        let halo = HaloPage {
            total: observed.total.into(),
            rows: observed
                .rows
                .into_iter()
                .map(|row| HaloRow {
                    key: row.key.into(),
                    counts: row.traffic.into(),
                })
                .collect(),
            next: observed.next.map(Into::into),
        };
        let peers = peers(
            network.members,
            peer_after.as_deref(),
            peer_limit as usize,
            &self.halo,
        );
        let transfers = self.blobs.transfers();
        let blobs = BlobTransfers {
            fetching: transfers.fetching.into(),
            serving: transfers.serving.into(),
        };
        let observed = self.egress_traffic(egress_after.as_deref(), egress_limit as usize);
        let egress = EgressPage {
            total: observed.total.into(),
            rows: observed
                .rows
                .into_iter()
                .map(|row| EgressRow {
                    service: row.service,
                    counts: row.counts.into(),
                })
                .collect(),
            next: observed.next,
        };
        let http = self.http_traffic().into();
        Ok(Ok(Page {
            node_key: self.halo.me().as_ref().to_vec(),
            observed_at_ms: self.now(),
            node_started_at_ms: self.started.at_ms,
            node_started_at_height: self.started.height,
            tip_height: network.height,
            halo,
            peers,
            blobs,
            http,
            egress,
        }))
    }
}

#[cfg(test)]
mod tests;
