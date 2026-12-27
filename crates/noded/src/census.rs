//! What the queries this node's clients ask burn: one `query_fuel` line as each epoch ends, the
//! measure `load.query_fuel` is set from, and by program since the node started, for `/v1/health`.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Arc;

use abi::ProgramId;
use tokio::sync::{mpsc, watch};

pub(crate) struct Queried {
    pub(crate) program: ProgramId,
    pub(crate) fuel: u64,
    pub(crate) ran_out: bool,
}

/// Every program's queries since the node started. One that burned nothing ran no program, whatever name it
/// asked for, so names nobody runs under take no room here.
pub(crate) struct Asked(watch::Sender<BTreeMap<ProgramId, Sum>>);

#[derive(Default)]
struct Sum {
    queries: u64,
    ran_out: u64,
    fuel: u64,
    most_fuel: u64,
}

impl Default for Asked {
    fn default() -> Asked {
        Asked(watch::Sender::new(BTreeMap::new()))
    }
}

impl Asked {
    fn observe(&self, queried: &Queried) {
        if queried.fuel == 0 {
            return;
        }
        self.0.send_modify(|programs| {
            let sum = programs.entry(queried.program.clone()).or_default();
            sum.queries += 1;
            sum.ran_out += u64::from(queried.ran_out);
            sum.fuel = sum.fuel.saturating_add(queried.fuel);
            sum.most_fuel = sum.most_fuel.max(queried.fuel);
        });
    }

    pub(crate) fn told(&self) -> Vec<crate::wire::health::Queried> {
        let mut told: Vec<crate::wire::health::Queried> = self
            .0
            .borrow()
            .iter()
            .map(|(program, sum)| crate::wire::health::Queried {
                program: program.clone(),
                queries: sum.queries,
                ran_out: sum.ran_out,
                fuel: sum.fuel,
                most_fuel: sum.most_fuel,
            })
            .collect();
        told.sort_by_key(|row| Reverse(row.fuel));
        told
    }
}

const WIDTHS: usize = u64::BITS as usize + 1;

struct Tally {
    epoch: u64,
    count: u64,
    ran_out: u64,
    max: u64,
    max_program: ProgramId,
    widths: [u64; WIDTHS],
}

impl Tally {
    fn new(epoch: u64) -> Tally {
        Tally {
            epoch,
            count: 0,
            ran_out: 0,
            max: 0,
            max_program: ProgramId::new(),
            widths: [0; WIDTHS],
        }
    }

    fn observe(&mut self, queried: Queried) {
        self.count += 1;
        self.ran_out += u64::from(queried.ran_out);
        self.widths[width(queried.fuel)] += 1;
        if queried.fuel >= self.max {
            self.max = queried.fuel;
            self.max_program = queried.program;
        }
    }

    fn at_most(&self, percent: u128) -> u64 {
        let wanted = (u128::from(self.count) * percent).div_ceil(100);
        let mut seen = 0;
        for (width, count) in self.widths.iter().enumerate() {
            seen += u128::from(*count);
            if seen >= wanted {
                return most_of(width);
            }
        }
        u64::MAX
    }

    fn log(&self, height: u64) {
        tracing::info!(
            target: "ducktape::query",
            event = "query_fuel",
            epoch = self.epoch,
            height,
            count = self.count,
            ran_out = self.ran_out,
            max = self.max,
            max_program = %self.max_program,
            p50_at_most = self.at_most(50),
            p99_at_most = self.at_most(99),
            "the fuel the queries this node answered burned over the epoch"
        );
    }
}

fn width(fuel: u64) -> usize {
    (u64::BITS - fuel.leading_zeros()) as usize
}

fn most_of(width: usize) -> u64 {
    1u64.checked_shl(width as u32)
        .map_or(u64::MAX, |past| past - 1)
}

enum Heard {
    Tip,
    Queried(Queried),
    Ended,
}

pub(crate) async fn census(
    epoch_length: u64,
    mut queries: mpsc::UnboundedReceiver<Queried>,
    mut tips: watch::Receiver<u64>,
    asked: Arc<Asked>,
) {
    let mut tally = Tally::new(*tips.borrow_and_update() / epoch_length);
    loop {
        let heard = tokio::select! {
            biased;
            changed = tips.changed() => match changed {
                Ok(()) => Heard::Tip,
                Err(_) => Heard::Ended,
            },
            Some(queried) = queries.recv() => Heard::Queried(queried),
        };
        match heard {
            Heard::Tip => tally = tipped(tally, epoch_length, &mut queries, &mut tips, &asked),
            Heard::Queried(queried) => ran(queried, &mut tally, &asked),
            Heard::Ended => return,
        }
    }
}

fn ran(queried: Queried, tally: &mut Tally, asked: &Asked) {
    asked.observe(&queried);
    tally.observe(queried);
}

fn tipped(
    mut tally: Tally,
    epoch_length: u64,
    queries: &mut mpsc::UnboundedReceiver<Queried>,
    tips: &mut watch::Receiver<u64>,
    asked: &Asked,
) -> Tally {
    let height = *tips.borrow_and_update();
    let epoch = height / epoch_length;
    if epoch == tally.epoch {
        return tally;
    }
    while let Ok(queried) = queries.try_recv() {
        ran(queried, &mut tally, asked);
    }
    tally.log(height);
    Tally::new(epoch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queried(program: &str, fuel: u64, ran_out: bool) -> Queried {
        Queried {
            program: program.into(),
            fuel,
            ran_out,
        }
    }

    #[test]
    fn a_tally_names_the_most_fuel_and_its_program_and_the_power_of_two_at_each_percentile() {
        let mut tally = Tally::new(3);
        for fuel in 1..=100 {
            tally.observe(queried("chat", fuel * 1000, false));
        }
        tally.observe(queried("forge", 9_000_000, true));
        assert_eq!((tally.count, tally.ran_out), (101, 1));
        assert_eq!(
            (tally.max, tally.max_program.as_str()),
            (9_000_000, "forge")
        );
        assert_eq!(tally.at_most(50), 65_535);
        assert_eq!(tally.at_most(99), 131_071);
        assert_eq!(Tally::new(0).at_most(99), 0);
        let mut top = Tally::new(0);
        top.observe(queried("spin", u64::MAX, false));
        assert_eq!(top.at_most(50), u64::MAX);
    }

    #[test]
    fn a_tip_in_the_tallied_epoch_keeps_the_tally_and_one_past_it_starts_the_next() {
        let (sender, mut queries) = mpsc::unbounded_channel();
        let (tips, mut heard) = watch::channel(0);
        let mut tally = Tally::new(0);
        tally.observe(queried("chat", 5, false));
        tips.send(3).unwrap();
        let asked = Asked::default();
        let tally = tipped(tally, 4, &mut queries, &mut heard, &asked);
        assert_eq!((tally.epoch, tally.count), (0, 1));
        sender.send(queried("chat", 7, false)).unwrap();
        tips.send(4).unwrap();
        let tally = tipped(tally, 4, &mut queries, &mut heard, &asked);
        assert_eq!((tally.epoch, tally.count), (1, 0));
        assert!(queries.try_recv().is_err());
        assert_eq!(
            asked.told()[0].queries,
            1,
            "a query an epoch's end took in is counted too"
        );
    }

    #[test]
    fn every_query_since_the_start_adds_to_its_programs_row_and_most_fuel_comes_first() {
        let asked = Asked::default();
        for (program, fuel, ran_out) in [
            ("$reads", 9, false),
            ("files", 5, false),
            ("files", 30, true),
            ("nobody", 0, false),
        ] {
            asked.observe(&queried(program, fuel, ran_out));
        }
        let row = |program: &str, queries: u64, ran_out: u64, fuel: u64, most_fuel: u64| {
            crate::wire::health::Queried {
                program: program.to_owned(),
                queries,
                ran_out,
                fuel,
                most_fuel,
            }
        };
        assert_eq!(
            asked.told(),
            [row("files", 2, 1, 35, 30), row("$reads", 1, 0, 9, 9)]
        );
    }
}
