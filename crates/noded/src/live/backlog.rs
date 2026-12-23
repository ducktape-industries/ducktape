//! What a connection written one frame at a time (a websocket, a carried stream) writes next:
//! control, newest datagrams, then groups by priority, a superseded group cut short, so a slow
//! socket falls behind by groups and counts which track lost groups, why and how many.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use bytes::Bytes;
use live_wire::{Account, Alias, Control, DatagramHeader, Ending, GroupHeader, Priority, WsFrame};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;

use super::groups::{GroupOut, Groups};
use super::session::{Drained, Out, ws_group_frames};

/// What taking one drained unit did to the connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Taken {
    /// Held to write.
    Kept,
    /// More control waits than the session may hold: it is to close as behind.
    Behind,
}

/// The newest group of a track, as `Groups` queues it for a writer.
struct Stream {
    header: GroupHeader,
    priority: Priority,
    arrived: u64,
    started: bool,
    queue: mpsc::Receiver<GroupOut>,
}

/// The groups the socket writes, the newest of each track, and the ends owed to those superseded.
#[derive(Default)]
struct Streams {
    newest: HashMap<Alias, Stream>,
    ends: VecDeque<(GroupHeader, Ending)>,
    arrivals: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lost {
    OlderThanTheGroupWritten,
    SkippedForNewer,
    CutForNewer,
    DroppedByItsQueue,
    CutUpstream,
}

impl Lost {
    fn as_str(self) -> &'static str {
        match self {
            Lost::OlderThanTheGroupWritten => "late",
            Lost::SkippedForNewer => "skipped",
            Lost::CutForNewer => "cut",
            Lost::DroppedByItsQueue => "dropped",
            Lost::CutUpstream => "cut_upstream",
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Losing {
    from_group: u64,
    late: u64,
    skipped: u64,
    cut: u64,
    dropped: u64,
    cut_upstream: u64,
}

impl Losing {
    fn count(&mut self, lost: Lost) {
        let count = match lost {
            Lost::OlderThanTheGroupWritten => &mut self.late,
            Lost::SkippedForNewer => &mut self.skipped,
            Lost::CutForNewer => &mut self.cut,
            Lost::DroppedByItsQueue => &mut self.dropped,
            Lost::CutUpstream => &mut self.cut_upstream,
        };
        *count += 1;
    }
}

#[derive(Default)]
struct Losses {
    account: Option<Account>,
    publishers: HashMap<Alias, Account>,
    losing: HashMap<Alias, Losing>,
}

impl Losses {
    fn heard(&mut self, control: &Control) {
        match control {
            Control::Welcome(welcome) => self.account = Some(welcome.account),
            Control::Subscribed { alias, by, .. } => {
                self.publishers.insert(*alias, *by);
            }
            _ => {}
        }
    }

    fn lost(&mut self, header: GroupHeader, lost: Lost) {
        let account = self.account;
        let publisher = self.publishers.get(&header.alias).copied();
        let losing = self.losing.entry(header.alias).or_insert_with(|| {
            tracing::warn!(
                target: "ducktape::live",
                event = "live_track_losing",
                account,
                publisher,
                alias = header.alias,
                group = header.group,
                lost = lost.as_str(),
                "a track's groups stopped reaching a serial connection whole"
            );
            Losing {
                from_group: header.group,
                ..Losing::default()
            }
        });
        losing.count(lost);
    }

    fn whole(&mut self, header: GroupHeader) {
        let Some(losing) = self.losing.remove(&header.alias) else {
            return;
        };
        self.tell(header.alias, &losing, Some(header.group));
    }

    fn hand_over(&mut self) -> Vec<(Alias, Losing)> {
        let ended: Vec<(Alias, Losing)> = self.losing.drain().collect();
        for (alias, losing) in &ended {
            self.tell(*alias, losing, None);
        }
        ended
    }

    fn tell(&self, alias: Alias, losing: &Losing, whole_at: Option<u64>) {
        let event = match whole_at {
            Some(_) => "live_track_whole",
            None => "live_track_ended_losing",
        };
        tracing::info!(
            target: "ducktape::live",
            event,
            account = self.account,
            publisher = self.publishers.get(&alias).copied(),
            alias,
            from_group = losing.from_group,
            group = whole_at,
            late = losing.late,
            skipped = losing.skipped,
            cut = losing.cut,
            dropped = losing.dropped,
            cut_upstream = losing.cut_upstream,
            "a track's groups lost on a serial connection, until one was written whole or the connection ended"
        );
    }
}

impl Drop for Losses {
    fn drop(&mut self) {
        self.hand_over();
    }
}

impl Streams {
    fn open(
        &mut self,
        header: GroupHeader,
        priority: Priority,
        queue: mpsc::Receiver<GroupOut>,
        losses: &mut Losses,
    ) {
        let held = self
            .newest
            .get(&header.alias)
            .map(|stream| stream.header.group);
        let older_than_held = held.is_some_and(|group| header.group < group);
        if older_than_held {
            losses.lost(header, Lost::OlderThanTheGroupWritten);
            return;
        }
        if let Some(superseded) = self.newest.remove(&header.alias) {
            self.supersede(superseded, losses);
        }
        self.arrivals += 1;
        let stream = Stream {
            header,
            priority,
            arrived: self.arrivals,
            started: false,
            queue,
        };
        self.newest.insert(header.alias, stream);
    }

    fn supersede(&mut self, mut stream: Stream, losses: &mut Losses) {
        if !stream.started {
            losses.lost(stream.header, Lost::SkippedForNewer);
            return;
        }
        let complete = matches!(
            stream.queue.try_recv(),
            Ok(GroupOut::End { complete: true })
        );
        let end = match complete {
            true => {
                losses.whole(stream.header);
                Ending::Complete
            }
            false => {
                losses.lost(stream.header, Lost::CutForNewer);
                Ending::Cut
            }
        };
        self.ends.push_back((stream.header, end));
    }

    fn frames(&mut self, losses: &mut Losses) -> Option<Vec<WsFrame>> {
        let mut order: Vec<(Priority, u64, Alias)> = self
            .newest
            .iter()
            .map(|(alias, stream)| (stream.priority, stream.arrived, *alias))
            .collect();
        order.sort_unstable();
        order
            .into_iter()
            .find_map(|(_, _, alias)| self.stream_frames(alias, losses))
    }

    fn stream_frames(&mut self, alias: Alias, losses: &mut Losses) -> Option<Vec<WsFrame>> {
        let stream = self.newest.get_mut(&alias)?;
        let header = stream.header;
        match stream.queue.try_recv() {
            Ok(GroupOut::Object(body)) => {
                stream.started = true;
                Some(vec![WsFrame::Group {
                    header,
                    objects: vec![body.to_vec()],
                    end: Ending::More,
                }])
            }
            Ok(GroupOut::Batch(objects)) => {
                let frames = ws_group_frames(header, &objects, None);
                stream.started |= !frames.is_empty();
                Some(frames)
            }
            Ok(GroupOut::End { complete }) => {
                self.newest.remove(&alias);
                match complete {
                    true => losses.whole(header),
                    false => losses.lost(header, Lost::CutUpstream),
                }
                Some(vec![ending(header, complete)])
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let started = stream.started;
                self.newest.remove(&alias);
                losses.lost(header, Lost::DroppedByItsQueue);
                started.then(|| vec![ending(header, false)])
            }
        }
    }
}

fn ending(header: GroupHeader, complete: bool) -> WsFrame {
    let end = match complete {
        true => Ending::Complete,
        false => Ending::Cut,
    };
    WsFrame::Group {
        header,
        objects: Vec::new(),
        end,
    }
}

/// What one serial connection has yet to write, and what it writes next.
pub(super) struct Backlog {
    control_queue: usize,
    control: VecDeque<Control>,
    datagrams: HashMap<Alias, (DatagramHeader, Bytes)>,
    groups: Groups,
    streams: Streams,
    losses: Losses,
    closing: bool,
}

impl Backlog {
    pub(super) fn new(control_queue: usize, group_queue: usize) -> Backlog {
        Backlog {
            control_queue,
            control: VecDeque::new(),
            datagrams: HashMap::new(),
            groups: Groups::new(group_queue),
            streams: Streams::default(),
            losses: Losses::default(),
            closing: false,
        }
    }

    pub(super) fn take(&mut self, drained: Drained) -> Taken {
        match drained {
            Drained::Out(Out::Control(control)) => self.control(control),
            Drained::Out(Out::Object {
                header,
                object,
                body,
                priority,
            }) => self.object(header, object, body, priority),
            Drained::Out(Out::Group {
                header,
                priority,
                objects,
                end,
            }) => self.replay(header, priority, objects, end),
            Drained::Out(Out::GroupEnd {
                alias,
                group,
                complete,
            }) => self.ended(alias, group, complete),
            Drained::Out(Out::Datagram { header, payload }) => self.datagram(header, payload),
            Drained::Datagrams(datagrams) => self.datagrams(datagrams),
            Drained::Close => self.close(),
        }
    }

    pub(super) fn closed(&self) -> bool {
        self.closing && self.control.is_empty()
    }

    pub(super) fn frames(&mut self) -> Option<Vec<WsFrame>> {
        if let Some(control) = self.control.pop_front() {
            return Some(vec![WsFrame::Control(control)]);
        }
        if let Some((header, end)) = self.streams.ends.pop_front() {
            return Some(vec![WsFrame::Group {
                header,
                objects: Vec::new(),
                end,
            }]);
        }
        if let Some(alias) = self.datagrams.keys().next().copied() {
            let (header, payload) = self.datagrams.remove(&alias)?;
            return Some(vec![WsFrame::Datagram {
                header,
                payload: payload.to_vec(),
            }]);
        }
        self.streams.frames(&mut self.losses)
    }

    fn control(&mut self, control: Control) -> Taken {
        let full = self.control.len() >= self.control_queue;
        if full {
            return Taken::Behind;
        }
        self.losses.heard(&control);
        self.control.push_back(control);
        Taken::Kept
    }

    fn object(
        &mut self,
        header: GroupHeader,
        object: u32,
        body: Bytes,
        priority: Priority,
    ) -> Taken {
        if self.closing {
            return Taken::Kept;
        }
        let streams = &mut self.streams;
        let losses = &mut self.losses;
        let _ = self.groups.object(header, object, body, |header, queue| {
            streams.open(header, priority, queue, losses)
        });
        Taken::Kept
    }

    fn replay(
        &mut self,
        header: GroupHeader,
        priority: Priority,
        objects: Arc<Vec<Bytes>>,
        end: Option<bool>,
    ) -> Taken {
        if self.closing {
            return Taken::Kept;
        }
        let streams = &mut self.streams;
        let losses = &mut self.losses;
        let _ = self.groups.batch(header, objects, end, |header, queue| {
            streams.open(header, priority, queue, losses)
        });
        Taken::Kept
    }

    fn ended(&mut self, alias: Alias, group: u64, complete: bool) -> Taken {
        self.groups.end(alias, group, complete);
        Taken::Kept
    }

    fn datagram(&mut self, header: DatagramHeader, payload: Bytes) -> Taken {
        if self.closing {
            return Taken::Kept;
        }
        self.datagrams.insert(header.alias, (header, payload));
        Taken::Kept
    }

    fn datagrams(&mut self, datagrams: Vec<(DatagramHeader, Bytes)>) -> Taken {
        for (header, payload) in datagrams {
            self.datagram(header, payload);
        }
        Taken::Kept
    }

    fn close(&mut self) -> Taken {
        self.closing = true;
        self.datagrams.clear();
        self.streams = Streams::default();
        Taken::Kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROL: usize = 8;
    const QUEUE: usize = 4;
    const VIDEO: Priority = 128;

    fn backlog() -> Backlog {
        Backlog::new(CONTROL, QUEUE)
    }

    fn object(alias: Alias, group: u64, object: u32, priority: Priority) -> Drained {
        Drained::Out(Out::Object {
            header: GroupHeader { alias, group },
            object,
            body: Bytes::from_static(b"x"),
            priority,
        })
    }

    fn end(alias: Alias, group: u64, complete: bool) -> Drained {
        Drained::Out(Out::GroupEnd {
            alias,
            group,
            complete,
        })
    }

    fn written(backlog: &mut Backlog) -> Vec<WsFrame> {
        let mut frames = Vec::new();
        while let Some(more) = backlog.frames() {
            frames.extend(more);
        }
        frames
    }

    fn group(alias: Alias, group: u64, end: Ending) -> WsFrame {
        let objects = match end {
            Ending::More => vec![b"x".to_vec()],
            Ending::Complete | Ending::Cut | Ending::Other(_) => Vec::new(),
        };
        WsFrame::Group {
            header: GroupHeader { alias, group },
            objects,
            end,
        }
    }

    #[test]
    fn control_goes_first_then_datagrams_then_groups() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        let voice = DatagramHeader {
            alias: 2,
            group: 0,
            object: 0,
        };
        backlog.take(Drained::Datagrams(vec![(voice, Bytes::from_static(b"v"))]));
        backlog.take(Drained::Out(Out::Control(Control::GoAway { in_ms: 1 })));
        assert_eq!(
            written(&mut backlog),
            vec![
                WsFrame::Control(Control::GoAway { in_ms: 1 }),
                WsFrame::Datagram {
                    header: voice,
                    payload: b"v".to_vec(),
                },
                group(1, 0, Ending::More),
            ]
        );
    }

    #[test]
    fn control_past_the_sessions_bound_falls_behind() {
        let mut backlog = backlog();
        for _ in 0..CONTROL {
            assert_eq!(
                backlog.take(Drained::Out(Out::Control(Control::GoAway { in_ms: 1 }))),
                Taken::Kept
            );
        }
        assert_eq!(
            backlog.take(Drained::Out(Out::Control(Control::GoAway { in_ms: 1 }))),
            Taken::Behind
        );
    }

    #[test]
    fn a_newer_group_cuts_a_started_one_short_before_it_begins() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::More)]);
        backlog.take(object(1, 0, 1, VIDEO));
        backlog.take(object(1, 0, 2, VIDEO));
        backlog.take(object(1, 1, 0, VIDEO));
        backlog.take(object(1, 0, 3, VIDEO));
        assert_eq!(
            written(&mut backlog),
            vec![group(1, 0, Ending::Cut), group(1, 1, Ending::More)],
            "the rest of group 0 is dropped, late objects of it too"
        );
    }

    #[test]
    fn a_group_never_started_is_skipped_whole_for_a_newer_one() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        backlog.take(end(1, 0, true));
        backlog.take(object(1, 1, 0, VIDEO));
        backlog.take(object(1, 2, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 2, Ending::More)]);
    }

    #[test]
    fn a_group_written_whole_ends_as_its_publisher_ended_it() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::More)]);
        backlog.take(end(1, 0, true));
        backlog.take(object(1, 1, 0, VIDEO));
        assert_eq!(
            written(&mut backlog),
            vec![group(1, 0, Ending::Complete), group(1, 1, Ending::More)]
        );
    }

    #[test]
    fn a_group_past_its_queue_is_cut_after_what_it_held() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::More)]);
        for object_at in 1..=QUEUE as u32 + 2 {
            backlog.take(object(1, 0, object_at, VIDEO));
        }
        let mut cut = vec![group(1, 0, Ending::More); QUEUE];
        cut.push(group(1, 0, Ending::Cut));
        assert_eq!(written(&mut backlog), cut);
        backlog.take(end(1, 0, true));
        backlog.take(object(1, 1, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 1, Ending::More)]);
    }

    #[test]
    fn a_group_first_seen_past_its_object_0_is_not_written() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 3, VIDEO));
        assert_eq!(written(&mut backlog), Vec::new());
    }

    #[test]
    fn a_higher_priority_track_is_written_first() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        backlog.take(object(2, 0, 0, 0));
        assert_eq!(
            written(&mut backlog),
            vec![group(2, 0, Ending::More), group(1, 0, Ending::More)]
        );
    }

    #[test]
    fn a_replay_onto_a_started_group_cuts_it_and_a_replay_of_a_new_one_is_written_whole() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::More)]);
        let replay = |group| {
            Drained::Out(Out::Group {
                header: GroupHeader { alias: 1, group },
                priority: VIDEO,
                objects: Arc::new(vec![Bytes::from_static(b"x")]),
                end: Some(true),
            })
        };
        backlog.take(replay(0));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::Cut)]);
        backlog.take(replay(1));
        assert_eq!(
            written(&mut backlog),
            vec![group(1, 1, Ending::More), group(1, 1, Ending::Complete)]
        );
    }

    fn welcome(account: Account) -> Drained {
        Drained::Out(Out::Control(Control::Welcome(live_wire::Welcome {
            account,
            datagrams: false,
        })))
    }

    fn subscribed(alias: Alias, by: Account) -> Drained {
        Drained::Out(Out::Control(Control::Subscribed {
            request: 7,
            alias,
            by,
            mode: live_wire::Mode::Stream,
            latest: None,
        }))
    }

    #[test]
    fn a_new_publications_first_group_is_written_beside_the_old_ones_queued_group() {
        let mut backlog = backlog();
        backlog.take(object(1, 41, 0, VIDEO));
        backlog.take(subscribed(2, 18));
        backlog.take(object(2, 0, 0, VIDEO));
        let written = written(&mut backlog);
        assert!(
            written.contains(&group(2, 0, Ending::More)),
            "its count is its own alias's: {written:?}"
        );
    }

    #[test]
    fn a_track_losing_groups_counts_each_loss_until_one_is_written_whole() {
        let mut backlog = backlog();
        backlog.take(welcome(15));
        backlog.take(subscribed(1, 18));
        written(&mut backlog);
        assert_eq!(backlog.losses.account, Some(15));
        assert_eq!(backlog.losses.publishers.get(&1), Some(&18));
        backlog.take(object(1, 0, 0, VIDEO));
        assert_eq!(written(&mut backlog), vec![group(1, 0, Ending::More)]);
        backlog.take(object(1, 2, 0, VIDEO));
        backlog.take(object(1, 1, 0, VIDEO));
        backlog.take(object(1, 3, 0, VIDEO));
        assert_eq!(
            written(&mut backlog),
            vec![group(1, 0, Ending::Cut), group(1, 3, Ending::More)]
        );
        assert_eq!(
            backlog.losses.losing.get(&1),
            Some(&Losing {
                from_group: 0,
                late: 1,
                skipped: 1,
                cut: 1,
                ..Losing::default()
            })
        );
        backlog.take(end(1, 3, true));
        assert_eq!(written(&mut backlog), vec![group(1, 3, Ending::Complete)]);
        assert_eq!(backlog.losses.losing.get(&1), None, "whole again");
    }

    #[test]
    fn a_group_its_queue_dropped_and_a_group_cut_upstream_are_each_counted() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        written(&mut backlog);
        for object_at in 1..=QUEUE as u32 + 2 {
            backlog.take(object(1, 0, object_at, VIDEO));
        }
        written(&mut backlog);
        backlog.take(end(1, 0, true));
        backlog.take(object(1, 1, 0, VIDEO));
        written(&mut backlog);
        backlog.take(end(1, 1, false));
        assert_eq!(written(&mut backlog), vec![group(1, 1, Ending::Cut)]);
        assert_eq!(
            backlog.losses.losing.get(&1),
            Some(&Losing {
                from_group: 0,
                dropped: 1,
                cut_upstream: 1,
                ..Losing::default()
            })
        );
    }

    #[test]
    fn a_track_still_losing_when_its_connection_ends_hands_over_its_counts() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        written(&mut backlog);
        backlog.take(object(1, 1, 0, VIDEO));
        assert_eq!(
            written(&mut backlog),
            vec![group(1, 0, Ending::Cut), group(1, 1, Ending::More)]
        );
        backlog.take(Drained::Close);
        written(&mut backlog);
        assert!(backlog.closed());
        assert_eq!(
            backlog.losses.hand_over(),
            vec![(
                1,
                Losing {
                    from_group: 0,
                    cut: 1,
                    ..Losing::default()
                }
            )]
        );
        assert!(backlog.losses.losing.is_empty(), "handed over once");
    }

    #[test]
    fn a_close_drops_media_and_keeps_control() {
        let mut backlog = backlog();
        backlog.take(object(1, 0, 0, VIDEO));
        backlog.take(Drained::Out(Out::Control(Control::GoAway { in_ms: 1 })));
        backlog.take(Drained::Close);
        assert!(!backlog.closed());
        backlog.take(object(1, 1, 0, VIDEO));
        assert_eq!(
            written(&mut backlog),
            vec![WsFrame::Control(Control::GoAway { in_ms: 1 })]
        );
        assert!(backlog.closed());
    }
}
