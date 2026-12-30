//! What the queries this node runs apart from its blocks cost it: every one since the node started, by its
//! kind, who asked it and how, for `/v1/health`, and of those its clients ask for one answer a `query_fuel`
//! line as each epoch ends, the measure `load.query_fuel` is set from.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use abi::ProgramId;
use abi::spread::Spread;
use host::{Cost, Hears};
use tokio::sync::{mpsc, watch};

use crate::wire::health::{Answered, By, Kind, Way};
use crate::work::{Known, List, Wanted, us};
use crate::{Context, Daemon};

/// Who asks a query and how, for whoever runs it to say with what it cost.
#[derive(Clone)]
pub(crate) struct Asking {
    by: By,
    way: Way,
    told: mpsc::UnboundedSender<Queried>,
}

pub(crate) struct Queried {
    by: By,
    way: Way,
    cost: Cost,
}

impl Asking {
    pub(crate) fn by_the_node() -> (Asking, mpsc::UnboundedReceiver<Queried>) {
        let (told, queries) = mpsc::unbounded_channel();
        let asking = Asking {
            by: By::Node,
            way: Way::Once,
            told,
        };
        (asking, queries)
    }

    pub(crate) fn of(&self, by: By, way: Way) -> Asking {
        let told = self.told.clone();
        Asking { by, way, told }
    }
}

impl Hears for Asking {
    fn cost(&self, cost: Cost) {
        let (by, way) = (self.by, self.way);
        let _ = self.told.send(Queried { by, way, cost });
    }
}

impl Queried {
    fn is_a_clients(&self) -> bool {
        a_clients(self.by, self.way)
    }
}

fn a_clients(by: By, way: Way) -> bool {
    let from_a_client = match by {
        By::Account | By::Halo | By::Network | By::Stranger => true,
        By::Program | By::Node => false,
    };
    from_a_client && way == Way::Once
}

/// Every query since the node started. One that burned nothing ran no program, whatever name it asked
/// for, so names nobody runs under take no room here.
#[derive(Default)]
pub(crate) struct Asked(watch::Sender<Sums>);

type Sums = BTreeMap<(By, Way, Arc<Kind>), Sum>;

#[derive(Default)]
struct Sum {
    queries: u64,
    ran_out: u64,
    fuel: u64,
    most_fuel: u64,
    spent: Duration,
    most: Duration,
    spread: Spread,
}

impl Sum {
    fn add(&mut self, other: &Sum) {
        self.queries += other.queries;
        self.ran_out += other.ran_out;
        self.fuel = self.fuel.saturating_add(other.fuel);
        self.most_fuel = self.most_fuel.max(other.most_fuel);
        self.spent += other.spent;
        self.most = self.most.max(other.most);
        self.spread.add(&other.spread);
    }
}

impl From<&Cost> for Sum {
    fn from(cost: &Cost) -> Sum {
        let mut spread = Spread::default();
        spread.took(cost.spent);
        Sum {
            queries: 1,
            ran_out: u64::from(cost.ran_out),
            fuel: cost.fuel,
            most_fuel: cost.fuel,
            spent: cost.spent,
            most: cost.spent,
            spread,
        }
    }
}

impl Asked {
    fn observe(&self, queried: &Queried, kind: Arc<Kind>) {
        if queried.cost.fuel == 0 {
            return;
        }
        self.0.send_modify(|kinds| {
            let sum = kinds.entry((queried.by, queried.way, kind)).or_default();
            sum.add(&Sum::from(&queried.cost));
        });
    }

    pub(crate) fn names(&self, program: &str) -> bool {
        let kinds = self.0.borrow();
        let mut programs = kinds
            .keys()
            .filter_map(|(_, _, kind)| kind.program.as_deref());
        programs.any(|named| abi::shown_name(named) == abi::shown_name(program))
    }

    pub(crate) fn told(&self) -> Vec<crate::wire::health::Queried> {
        let mut programs: BTreeMap<ProgramId, Sum> = BTreeMap::new();
        for ((by, way, kind), sum) in self.0.borrow().iter() {
            let program = kind.program.as_ref().filter(|_| a_clients(*by, *way));
            if let Some(program) = program {
                programs.entry(program.clone()).or_default().add(sum);
            }
        }
        let mut told: Vec<crate::wire::health::Queried> = programs
            .into_iter()
            .map(|(program, sum)| crate::wire::health::Queried {
                program,
                queries: sum.queries,
                ran_out: sum.ran_out,
                fuel: sum.fuel,
                most_fuel: sum.most_fuel,
            })
            .collect();
        told.sort_by_key(|row| Reverse(row.fuel));
        told
    }

    pub(crate) fn told_by_kind(&self, wanted: &Wanted) -> Option<Vec<Answered>> {
        if !wanted.lists.contains(&List::Queries) {
            return None;
        }
        let mut told: Vec<Answered> = self
            .0
            .borrow()
            .iter()
            .filter(|((_, _, kind), _)| wanted.takes(kind))
            .map(|((by, way, kind), sum)| Answered {
                by: *by,
                way: *way,
                kind: (**kind).clone(),
                queries: sum.queries,
                ran_out: sum.ran_out,
                fuel: sum.fuel,
                most_fuel: sum.most_fuel,
                us: us(sum.spent),
                most_us: us(sum.most),
                spread: sum.spread.buckets().to_vec(),
            })
            .collect();
        told.sort_by_key(|row| Reverse(row.us));
        Some(told)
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

    fn observe(&mut self, cost: Cost) {
        self.count += 1;
        self.ran_out += u64::from(cost.ran_out);
        self.widths[width(cost.fuel)] += 1;
        if cost.fuel >= self.max {
            self.max = cost.fuel;
            self.max_program = cost.work.program;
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

pub(crate) async fn census<E: Context>(
    daemon: Arc<Daemon<E>>,
    mut queries: mpsc::UnboundedReceiver<Queried>,
) {
    let epoch_length = daemon.network.epoch_length;
    let mut tips = daemon.tips.subscribe();
    let mut known = Known::kernels();
    let mut tally = Tally::new(*tips.borrow_and_update() / epoch_length);
    loop {
        let heard = tokio::select! {
            biased;
            Some(queried) = queries.recv() => Heard::Queried(queried),
            changed = tips.changed() => match changed {
                Ok(()) => Heard::Tip,
                Err(_) => Heard::Ended,
            },
        };
        match heard {
            Heard::Tip => tally = tipped(tally, epoch_length, &mut tips),
            Heard::Queried(queried) => ran(&daemon, &mut known, &mut tally, queried).await,
            Heard::Ended => return,
        }
    }
}

async fn ran<E: Context>(
    daemon: &Daemon<E>,
    known: &mut Known,
    tally: &mut Tally,
    queried: Queried,
) {
    let program = queried.cost.work.program.as_str();
    known.meets(daemon, BTreeSet::from([program])).await;
    let kind = known.kind(&queried.cost.work);
    daemon.asked.observe(&queried, kind);
    if queried.is_a_clients() {
        tally.observe(queried.cost);
    }
}

fn tipped(tally: Tally, epoch_length: u64, tips: &mut watch::Receiver<u64>) -> Tally {
    let height = *tips.borrow_and_update();
    let epoch = height / epoch_length;
    if epoch == tally.epoch {
        return tally;
    }
    tally.log(height);
    Tally::new(epoch)
}

#[cfg(test)]
mod tests {
    use abi::Purpose;
    use abi::spread::bucket_of;

    use super::*;
    use crate::wire::health::Call;
    use crate::work::tests::{known, wanted, work};

    fn cost(program: &str, fuel: u64, ran_out: bool) -> Cost {
        Cost {
            work: work(program, Purpose::Query(0)),
            fuel,
            ran_out,
            spent: Duration::from_micros(fuel),
        }
    }

    #[test]
    fn a_tally_names_the_most_fuel_and_its_program_and_the_power_of_two_at_each_percentile() {
        let mut tally = Tally::new(3);
        for fuel in 1..=100 {
            tally.observe(cost("chat", fuel * 1000, false));
        }
        tally.observe(cost("forge", 9_000_000, true));
        assert_eq!((tally.count, tally.ran_out), (101, 1));
        assert_eq!(
            (tally.max, tally.max_program.as_str()),
            (9_000_000, "forge")
        );
        assert_eq!(tally.at_most(50), 65_535);
        assert_eq!(tally.at_most(99), 131_071);
        assert_eq!(Tally::new(0).at_most(99), 0);
        let mut top = Tally::new(0);
        top.observe(cost("spin", u64::MAX, false));
        assert_eq!(top.at_most(50), u64::MAX);
    }

    #[test]
    fn a_tip_in_the_tallied_epoch_keeps_the_tally_and_one_past_it_starts_the_next() {
        let (tips, mut heard) = watch::channel(0);
        let mut tally = Tally::new(0);
        tally.observe(cost("chat", 5, false));
        tips.send(3).unwrap();
        let tally = tipped(tally, 4, &mut heard);
        assert_eq!((tally.epoch, tally.count), (0, 1));
        tips.send(4).unwrap();
        let tally = tipped(tally, 4, &mut heard);
        assert_eq!((tally.epoch, tally.count), (1, 0));
    }

    fn asked(costs: &[(By, Way, u8, u64)]) -> Asked {
        let (mut known, asked) = (known(), Asked::default());
        for (by, way, tag, fuel) in costs {
            let cost = Cost {
                work: work("chat", Purpose::Query(*tag)),
                ..cost("chat", *fuel, false)
            };
            let kind = known.kind(&cost.work);
            let (by, way) = (*by, *way);
            asked.observe(&Queried { by, way, cost }, kind);
        }
        asked
    }

    #[test]
    fn a_query_is_told_by_its_name_who_asked_it_and_how_with_the_most_time_first() {
        let asked = asked(&[
            (By::Account, Way::Once, 0, 5),
            (By::Account, Way::Once, 0, 30),
            (By::Account, Way::Same, 0, 50),
            (By::Node, Way::Once, 1, 9),
            (By::Stranger, Way::Once, 0, 0),
        ]);
        let row = |by: By, way: Way, name: &str, took: &[u64]| Answered {
            by,
            way,
            kind: Kind {
                program: Some("chat".to_owned()),
                call: Call::Query,
                name: name.to_owned(),
            },
            queries: took.len() as u64,
            ran_out: 0,
            fuel: took.iter().sum(),
            most_fuel: took.iter().copied().max().unwrap(),
            us: took.iter().sum(),
            most_us: took.iter().copied().max().unwrap(),
            spread: took.iter().map(|us| (bucket_of(*us), 1)).collect(),
        };
        let told = [
            row(By::Account, Way::Same, "room", &[50]),
            row(By::Account, Way::Once, "room", &[5, 30]),
            row(By::Node, Way::Once, "rooms_of", &[9]),
        ];
        let everything = wanted(&[List::Queries], None);
        assert_eq!(asked.told_by_kind(&everything).unwrap(), told);
        let of_chats = wanted(&[List::Queries], Some("chat"));
        assert_eq!(asked.told_by_kind(&of_chats).unwrap(), told);
        let of_files = wanted(&[List::Queries], Some("files"));
        assert!(asked.told_by_kind(&of_files).unwrap().is_empty());
        assert_eq!(asked.told_by_kind(&wanted(&[List::Runs], None)), None);
        assert!(asked.names("chat") && !asked.names("files"));
    }

    #[test]
    fn a_programs_queries_are_those_clients_asked_for_one_answer_whoever_they_are() {
        let asked = asked(&[
            (By::Account, Way::Once, 0, 5),
            (By::Halo, Way::Once, 0, 30),
            (By::Network, Way::Once, 0, 1),
            (By::Stranger, Way::Once, 1, 1),
            (By::Program, Way::Once, 0, 100),
            (By::Node, Way::Once, 0, 100),
            (By::Account, Way::Standing, 0, 100),
            (By::Account, Way::Rerun, 0, 100),
            (By::Account, Way::Same, 0, 100),
        ]);
        let chat = crate::wire::health::Queried {
            program: "chat".to_owned(),
            queries: 4,
            ran_out: 0,
            fuel: 37,
            most_fuel: 30,
        };
        assert_eq!(asked.told(), [chat]);
    }
}
