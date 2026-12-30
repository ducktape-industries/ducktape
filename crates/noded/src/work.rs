//! What blocks spent, by kind of work, since the node started, for `/v1/health`. The writer hands each
//! block's counts over and goes on; the task here names them as each program's own code names its ops,
//! its queries and its tables, and adds them up.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use abi::role::reads;
use abi::section::schema::{SECTION, returned, roots};
use abi::spread::Spread;
use abi::{BlobId, ProgramId, Purpose};
use borsh::BorshDeserialize;
use borsh::schema::{BorshSchemaContainer, Definition};
use host::clock::{Asked, Came, Framed, Read, Work};
use host::{Inside, Places, Ran, Stood};
use state::Writes;
use tokio::sync::{mpsc, watch};

use crate::wire::health::{self, Applied, Call, Counted, Kind, Slow, Stepped, Table, Worked};
use crate::{Context, Daemon, Result};

/// What one block spent, as the writer counted it.
pub(crate) struct Block {
    pub(crate) total: Duration,
    pub(crate) executing: Duration,
    pub(crate) committing: Duration,
    pub(crate) steps: Vec<(Step, Duration)>,
    pub(crate) inside: Arc<Inside>,
    pub(crate) wrote: Option<Wrote>,
    pub(crate) slow: Option<Slow>,
}

/// A part of a block, and what it is within.
pub(crate) type Step = (&'static str, &'static str);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wrote {
    pub(crate) writes: Arc<Writes>,
    pub(crate) stood: Arc<Stood>,
    pub(crate) places: Arc<Places>,
}

/// Every block since the node started.
pub(crate) struct Every(watch::Sender<Sums>);

#[derive(Default)]
struct Sums {
    blocks: u64,
    total: Duration,
    executing: Duration,
    committing: Duration,
    spread: Spread,
    steps: BTreeMap<Step, Duration>,
    counts: Counts,
}

pub(crate) type Frames = BTreeMap<(Came, Arc<Kind>), Framed>;

#[derive(Default)]
struct Counts {
    frames: Frames,
    runs: BTreeMap<Arc<Kind>, Ran>,
    questions: BTreeMap<(Option<ProgramId>, Arc<Kind>), Asked>,
    tables: BTreeMap<(ProgramId, Option<String>), Used>,
}

/// A row as a block left it, and whether it was there before.
struct Row<'a> {
    value: Option<&'a [u8]>,
    stood: bool,
}

#[derive(Clone, Copy, Default)]
struct Used {
    gets: u64,
    scans: u64,
    scanned: u64,
    written: u64,
    added: u64,
    deleted: u64,
    bytes: u64,
}

/// Which of the counts a request asks for, and of which program alone where it names one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) lists: BTreeSet<List>,
    pub(crate) program: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum List {
    Frames,
    Runs,
    Questions,
    Tables,
    Queries,
    Routes,
    Stored,
}

/// What a program's code names its ops, its queries and its tables, a table by the prefix of its keys.
#[derive(Default)]
struct Names {
    ops: BTreeMap<u8, String>,
    queries: BTreeMap<u8, String>,
    tables: Vec<String>,
}

/// The programs met so far with the code each was last seen to run, and one copy of every kind of
/// their work. A name no program runs under is never one of them, whoever sends to it.
pub(crate) struct Known {
    programs: BTreeMap<ProgramId, (Option<BlobId>, Names)>,
    kinds: BTreeSet<Arc<Kind>>,
}

pub(crate) async fn summed<E: Context>(
    daemon: Arc<Daemon<E>>,
    mut blocks: mpsc::UnboundedReceiver<Block>,
) {
    let mut known = Known::kernels();
    while let Some(block) = blocks.recv().await {
        known.meets(&daemon, block.programs()).await;
        let counts = known.counts(&block);
        if let Some(slow) = &block.slow {
            let programs = programs(&counts.runs);
            daemon
                .slowed
                .keep(slow.clone(), programs, counts.frames.clone());
        }
        daemon.every.add(&block, counts);
    }
}

impl Block {
    fn programs(&self) -> BTreeSet<&str> {
        let Inside {
            runs,
            outside_programs: _,
            frames,
            questions,
            reads,
        } = &*self.inside;
        let ran = runs.keys().map(|work| work.program.as_str());
        let sent_to = frames.keys().map(|(_, work)| work.program.as_str());
        let asked = questions
            .keys()
            .map(|question| question.of.program.as_str());
        let read = reads.keys().map(String::as_str);
        let wrote = self.wrote.iter().flat_map(Wrote::programs);
        ran.chain(sent_to)
            .chain(asked)
            .chain(read)
            .chain(wrote)
            .collect()
    }
}

impl Wrote {
    fn programs(&self) -> impl Iterator<Item = &str> {
        let written = self.writes.programs.keys();
        written.map(|place| self.places.runs_at(place))
    }

    fn rows(&self) -> impl Iterator<Item = (&str, &[u8], Row<'_>)> {
        self.writes.programs.iter().flat_map(|(place, rows)| {
            let program = self.places.runs_at(place);
            let stood = self.stood.get(place);
            rows.iter().map(move |(key, value)| {
                let row = Row {
                    value: value.as_deref(),
                    stood: stood.is_some_and(|stood| stood.contains(key)),
                };
                (program, key.as_slice(), row)
            })
        })
    }
}

impl Known {
    pub(crate) fn kernels() -> Known {
        let asks = borsh::schema_container_of::<reads::Op>();
        let reads = Names {
            ops: variants(&asks, asks.declaration()),
            ..Names::default()
        };
        Known {
            programs: BTreeMap::from([
                (reads::PROGRAM.to_owned(), (None, reads)),
                (abi::bulk::PROGRAM.to_owned(), (None, Names::default())),
                (abi::carrier::PROGRAM.to_owned(), (None, Names::default())),
            ]),
            kinds: BTreeSet::new(),
        }
    }

    pub(crate) async fn meets<E: Context>(&mut self, daemon: &Daemon<E>, programs: BTreeSet<&str>) {
        let Ok(view) = daemon.view() else {
            return;
        };
        let running = programs
            .into_iter()
            .filter_map(|program| Some((program, view.source().code(program)?)));
        let changed: Vec<(ProgramId, BlobId)> = running
            .filter(|(program, code)| {
                let met = self.programs.get(*program).and_then(|(code, _)| *code);
                met != Some(*code)
            })
            .map(|(program, code)| (program.to_owned(), code))
            .collect();
        for (program, code) in changed {
            let names = match Names::read(daemon, code).await {
                Ok(names) => names,
                Err(error) => {
                    tracing::warn!(
                        target: "ducktape::node",
                        event = "schema_unread",
                        %program,
                        %error,
                        "the node counts what this program does without the names its code gives it"
                    );
                    Names::default()
                }
            };
            self.programs.insert(program, (Some(code), names));
        }
    }

    fn names(&self, program: &str) -> Option<&Names> {
        self.programs.get(program).map(|(_, names)| names)
    }

    pub(crate) fn kind(&mut self, work: &Work) -> Arc<Kind> {
        let names = self.names(&work.program);
        let named = |given: Option<&String>, tag: u8| {
            given.map_or_else(|| format!("#{tag}"), String::clone)
        };
        let (call, name) = match work.purpose {
            Purpose::Op(tag) => {
                let given = names.and_then(|names| names.ops.get(&tag));
                (Call::Op, named(given, tag))
            }
            Purpose::Query(tag) => {
                let given = names.and_then(|names| names.queries.get(&tag));
                (Call::Query, named(given, tag))
            }
            Purpose::Kernel(name) => (Call::Kernel, name.to_owned()),
        };
        let kind = Kind {
            program: names.map(|_| work.program.clone()),
            call,
            name,
        };
        if let Some(kept) = self.kinds.get(&kind) {
            return kept.clone();
        }
        let kind = Arc::new(kind);
        self.kinds.insert(kind.clone());
        kind
    }

    fn counts(&mut self, block: &Block) -> Counts {
        let mut counts = Counts::default();
        for ((came, work), framed) in &block.inside.frames {
            let kept = counts.frames.entry((*came, self.kind(work))).or_default();
            kept.add(framed);
        }
        for (work, ran) in &block.inside.runs {
            counts.runs.entry(self.kind(work)).or_default().add(ran);
        }
        for (question, asked) in &block.inside.questions {
            let kind = (question.by.clone(), self.kind(&question.of));
            counts.questions.entry(kind).or_default().add(asked);
        }
        for (program, reads) in &block.inside.reads {
            for read in reads {
                let table = self.table(program, read.key());
                counts.tables.entry(table).or_default().read(read);
            }
        }
        for (program, key, row) in block.wrote.iter().flat_map(Wrote::rows) {
            let table = self.table(program, key);
            counts.tables.entry(table).or_default().wrote(key, row);
        }
        counts
    }

    fn table(&self, program: &str, key: &[u8]) -> (ProgramId, Option<String>) {
        let names = self.names(program);
        let table = names.and_then(|names| names.table(key));
        (program.to_owned(), table.map(str::to_owned))
    }
}

impl Names {
    async fn read<E: Context>(daemon: &Daemon<E>, code: BlobId) -> Result<Names> {
        let store = daemon.blobs.store().clone();
        crate::offload(move || Names::carried(&store, &code)).await?
    }

    fn carried(store: &blob::Blobs, code: &BlobId) -> Result<Names> {
        let kept = blob::Decoded::default();
        let carried = crate::section::carried(SECTION, |offset, want| {
            Ok(store.read(code, offset, want, &kept)?)
        })?;
        let Some(Some(section)) = carried else {
            return Ok(Names::default());
        };
        let schema = BorshSchemaContainer::try_from_slice(&section)?;
        Ok(Names::declared(&schema).unwrap_or_default())
    }

    fn declared(schema: &BorshSchemaContainer) -> Option<Names> {
        let roots = roots(schema)?;
        let declared = roots.tables.and_then(|tables| returned(schema, tables));
        let mut tables: Vec<String> = declared
            .unwrap_or_default()
            .into_iter()
            .map(|(prefix, _)| prefix.to_owned())
            .collect();
        tables.sort_by_key(|prefix| Reverse(prefix.len()));
        Some(Names {
            ops: variants(schema, roots.op),
            queries: variants(schema, roots.query),
            tables,
        })
    }

    fn table(&self, key: &[u8]) -> Option<&str> {
        let mut longest_first = self.tables.iter();
        let table = longest_first.find(|prefix| key.starts_with(prefix.as_bytes()));
        table.map(String::as_str)
    }
}

fn variants(schema: &BorshSchemaContainer, declaration: &str) -> BTreeMap<u8, String> {
    let Some(Definition::Enum { variants, .. }) = schema.get_definition(declaration) else {
        return BTreeMap::new();
    };
    variants
        .iter()
        .filter_map(|(tag, name, _)| Some((u8::try_from(*tag).ok()?, borsh_json::spelled(name))))
        .collect()
}

fn programs(runs: &BTreeMap<Arc<Kind>, Ran>) -> BTreeMap<String, Ran> {
    let mut programs: BTreeMap<String, Ran> = BTreeMap::new();
    for (kind, ran) in runs {
        let program = kind.program.clone().unwrap_or_default();
        programs.entry(program).or_default().add(ran);
    }
    programs
}

impl Used {
    fn read(&mut self, read: &Read) {
        match read {
            Read::Get(_) => self.gets += 1,
            Read::Scan { rows, .. } => {
                self.scans += 1;
                self.scanned += rows;
            }
        }
    }

    fn wrote(&mut self, key: &[u8], Row { value, stood }: Row<'_>) {
        match value {
            Some(_) => {
                self.written += 1;
                self.added += u64::from(!stood);
            }
            None if stood => self.deleted += 1,
            None => return,
        }
        self.bytes += (key.len() + value.map_or(0, <[u8]>::len)) as u64;
    }

    fn add(&mut self, other: &Used) {
        self.gets += other.gets;
        self.scans += other.scans;
        self.scanned += other.scanned;
        self.written += other.written;
        self.added += other.added;
        self.deleted += other.deleted;
        self.bytes += other.bytes;
    }
}

impl Counts {
    fn add(&mut self, block: Counts) {
        let Counts {
            frames,
            runs,
            questions,
            tables,
        } = block;
        for (kind, framed) in frames {
            self.frames.entry(kind).or_default().add(&framed);
        }
        for (kind, ran) in runs {
            self.runs.entry(kind).or_default().add(&ran);
        }
        for (kind, asked) in questions {
            self.questions.entry(kind).or_default().add(&asked);
        }
        for (table, used) in tables {
            self.tables.entry(table).or_default().add(&used);
        }
    }

    fn names(&self, program: &str) -> bool {
        let is_it =
            |named: Option<&str>| named.map(abi::shown_name) == Some(abi::shown_name(program));
        let of_it = |kind: &Kind| is_it(kind.program.as_deref());
        let mut questions = self.questions.keys();
        self.frames.keys().any(|(_, kind)| of_it(kind))
            || self.runs.keys().any(|kind| of_it(kind))
            || questions.any(|(by, kind)| of_it(kind) || is_it(by.as_deref()))
            || self.tables.keys().any(|(named, _)| is_it(Some(named)))
    }

    fn told(&self, wanted: &Wanted) -> Counted {
        let asked_for = |list: List| wanted.lists.contains(&list);
        Counted {
            program: wanted.program.clone(),
            frames: asked_for(List::Frames).then(|| {
                let frames = self.frames.iter();
                framed(frames.filter(|((_, kind), _)| wanted.takes(kind)))
            }),
            runs: asked_for(List::Runs).then(|| self.runs_told(wanted)),
            questions: asked_for(List::Questions).then(|| self.questions_told(wanted)),
            tables: asked_for(List::Tables).then(|| self.tables_told(wanted)),
        }
    }

    fn runs_told(&self, wanted: &Wanted) -> Vec<Worked> {
        let runs = self.runs.iter();
        let mut runs: Vec<(&Arc<Kind>, &Ran)> =
            runs.filter(|(kind, _)| wanted.takes(kind)).collect();
        runs.sort_by_key(|(_, ran)| Reverse(ran.total()));
        runs.into_iter()
            .map(|(kind, ran)| Worked {
                kind: Kind::clone(kind),
                runs: ran.runs,
                refused: ran.refused,
                own_us: us(ran.own),
                state_us: us(ran.state),
                blobs_us: us(ran.blobs),
                queries_us: us(ran.queries),
                loading_us: us(ran.loading),
                parking_us: us(ran.parking),
                instances_us: us(ran.instances),
                spread: ran.spread.buckets().to_vec(),
            })
            .collect()
    }

    fn questions_told(&self, wanted: &Wanted) -> Vec<health::Asked> {
        let questions = self.questions.iter();
        let mut told: Vec<health::Asked> = questions
            .filter(|((by, kind), _)| wanted.takes(kind) || wanted.names(by.as_deref()))
            .map(|((by, kind), asked)| health::Asked {
                by: by.clone(),
                kind: Kind::clone(kind),
                asked: asked.asked,
                again: asked.again,
                anew: asked.anew,
                us: us(asked.spent),
                spread: asked.spread.buckets().to_vec(),
            })
            .collect();
        told.sort_by_key(|row| Reverse(row.us));
        told
    }

    fn tables_told(&self, wanted: &Wanted) -> Vec<Table> {
        let tables = self.tables.iter();
        let mut told: Vec<Table> = tables
            .filter(|((program, _), _)| wanted.names(Some(program)))
            .map(|((program, table), used)| Table {
                program: program.clone(),
                table: table.clone(),
                gets: used.gets,
                scans: used.scans,
                scanned: used.scanned,
                written: used.written,
                added: used.added,
                deleted: used.deleted,
                bytes: used.bytes,
            })
            .collect();
        told.sort_by_key(|row| Reverse(row.gets + row.scanned + row.written + row.deleted));
        told
    }
}

impl Wanted {
    pub(crate) fn takes(&self, kind: &Kind) -> bool {
        self.names(kind.program.as_deref())
    }

    pub(crate) fn names(&self, program: Option<&str>) -> bool {
        let Some(wanted) = &self.program else {
            return true;
        };
        program.map(abi::shown_name) == Some(abi::shown_name(wanted))
    }
}

pub(crate) fn framed<'f>(
    frames: impl Iterator<Item = (&'f (Came, Arc<Kind>), &'f Framed)>,
) -> Vec<health::Framed> {
    let mut told: Vec<health::Framed> = frames
        .map(|((came, kind), framed)| health::Framed {
            came: match came {
                Came::Sent => health::Came::Sent,
                Came::Booked => health::Came::Booked,
                Came::Hook => health::Came::Hook,
                Came::Owed => health::Came::Owed,
            },
            kind: Kind::clone(kind),
            frames: framed.frames,
            us: us(framed.spent),
            spread: framed.spread.buckets().to_vec(),
        })
        .collect();
    told.sort_by_key(|row| Reverse(row.us));
    told
}

impl Every {
    pub(crate) fn new() -> Every {
        Every(watch::Sender::new(Sums::default()))
    }

    fn add(&self, block: &Block, counts: Counts) {
        self.0.send_modify(|sums| {
            sums.blocks += 1;
            sums.total += block.total;
            sums.executing += block.executing;
            sums.committing += block.committing;
            sums.spread.took(block.total);
            for (step, spent) in &block.steps {
                *sums.steps.entry(*step).or_default() += *spent;
            }
            sums.counts.add(counts);
        });
    }

    pub(crate) fn names(&self, program: &str) -> bool {
        self.0.borrow().counts.names(program)
    }

    pub(crate) fn told(&self, wanted: Option<&Wanted>) -> Applied {
        let sums = self.0.borrow();
        let mut steps: Vec<Stepped> = sums
            .steps
            .iter()
            .map(|((within, step), spent)| Stepped {
                within: (*within).to_owned(),
                step: (*step).to_owned(),
                us: us(*spent),
            })
            .collect();
        steps.sort_by_key(|row| Reverse(row.us));
        let mut programs: Vec<(String, Ran)> = programs(&sums.counts.runs).into_iter().collect();
        programs.sort_by_key(|(_, ran)| Reverse(ran.total()));
        Applied {
            blocks: sums.blocks,
            total_us: us(sums.total),
            executing_us: us(sums.executing),
            committing_us: us(sums.committing),
            spread: sums.spread.buckets().to_vec(),
            steps,
            programs: programs
                .into_iter()
                .map(|(program, ran)| health::Ran {
                    program,
                    runs: ran.runs,
                    own_us: us(ran.own),
                    state_us: us(ran.state),
                    blobs_us: us(ran.blobs),
                    queries_us: us(ran.queries),
                    loading_us: us(ran.loading),
                    parking_us: us(ran.parking),
                    instances_us: us(ran.instances),
                })
                .collect(),
            counted: wanted.map(|wanted| sums.counts.told(wanted)),
        }
    }
}

pub(crate) fn us(spent: Duration) -> u64 {
    spent.as_micros() as u64
}

#[cfg(test)]
pub(crate) mod tests {
    use abi::section::schema::{interface, table};
    use abi::spread::bucket_of;
    use borsh::BorshSchema;
    use host::clock::Question;

    use super::*;

    #[allow(dead_code)]
    #[derive(BorshSchema)]
    enum Op {
        Post(String),
        CarryOn,
    }

    #[allow(dead_code)]
    #[derive(BorshSchema)]
    enum Query {
        Room,
        RoomsOf(u64),
    }

    pub(crate) fn known() -> Known {
        let tables = [table::<String>("room/"), table::<u64>("room/seen/")];
        let schema = interface::<Op, Query, u64>("chat", &[], &tables);
        let mut known = Known::kernels();
        let names = Names::declared(&schema).unwrap();
        known.programs.insert("chat".to_owned(), (None, names));
        known
    }

    pub(crate) fn work(program: &str, purpose: Purpose) -> Work {
        Work {
            program: program.to_owned(),
            purpose,
        }
    }

    fn us(us: u64) -> Duration {
        Duration::from_micros(us)
    }

    fn spread(took_us: &[u64]) -> Spread {
        let mut spread = Spread::default();
        for took in took_us {
            spread.took(us(*took));
        }
        spread
    }

    #[test]
    fn work_has_the_name_its_programs_code_gives_it_or_its_tag_and_no_name_nobody_runs_under() {
        let mut known = known();
        let mut named = |program: &str, purpose: Purpose| {
            let kind = known.kind(&work(program, purpose));
            (kind.program.clone(), kind.call, kind.name.clone())
        };
        let chats = |call: Call, name: &str| (Some("chat".to_owned()), call, name.to_owned());
        assert_eq!(named("chat", Purpose::Op(1)), chats(Call::Op, "carry_on"));
        assert_eq!(named("chat", Purpose::Op(9)), chats(Call::Op, "#9"));
        assert_eq!(
            named("chat", Purpose::Query(1)),
            chats(Call::Query, "rooms_of")
        );
        assert_eq!(
            named("chat", Purpose::Kernel("hook")),
            chats(Call::Kernel, "hook")
        );
        let sent_to_nobody = (None, Call::Op, "#1".to_owned());
        assert_eq!(named("chatt", Purpose::Op(1)), sent_to_nobody);
        let (_, _, asks_the_kernel) = named(reads::PROGRAM, Purpose::Op(0));
        assert!(!asks_the_kernel.starts_with('#'), "{asks_the_kernel}");
    }

    fn a_block() -> Block {
        let framed = |spent: u64| Framed {
            frames: 1,
            spent: us(spent),
            spread: spread(&[spent]),
        };
        let posted = Ran {
            runs: 1,
            own: us(200),
            instances: us(50),
            spread: spread(&[250]),
            ..Ran::default()
        };
        let carried_on = Ran {
            runs: 1,
            refused: 1,
            own: us(300),
            state: us(300),
            spread: spread(&[600]),
            ..Ran::default()
        };
        let read = Ran {
            runs: 1,
            own: us(800),
            spread: spread(&[800]),
            ..Ran::default()
        };
        let asked = Asked {
            asked: 3,
            again: 1,
            anew: 1,
            spent: us(40),
            spread: spread(&[24, 1, 15]),
        };
        let rows = BTreeMap::from([
            (b"room/1".to_vec(), Some(b"tidy".to_vec())),
            (b"room/seen/2".to_vec(), None),
            (b"room/seen/3".to_vec(), None),
        ]);
        let stood = BTreeSet::from([b"room/seen/2".to_vec()]);
        let scanned = Read::Scan {
            from: b"room/seen/".to_vec(),
            rows: 3,
        };
        Block {
            total: us(2_000),
            executing: us(900),
            committing: us(800),
            steps: vec![
                (("block", "committing"), us(800)),
                (("block", "executing"), us(900)),
            ],
            inside: Arc::new(Inside {
                runs: BTreeMap::from([
                    (work("chat", Purpose::Op(0)), posted),
                    (work("chat", Purpose::Op(1)), carried_on),
                    (work("$reads", Purpose::Kernel("hook")), read),
                ]),
                frames: BTreeMap::from([
                    ((Came::Sent, work("chat", Purpose::Op(0))), framed(300)),
                    ((Came::Booked, work("chat", Purpose::Op(1))), framed(700)),
                    ((Came::Sent, work("chatt", Purpose::Op(7))), framed(5)),
                    ((Came::Sent, work("caht", Purpose::Op(7))), framed(5)),
                ]),
                questions: BTreeMap::from([(
                    Question {
                        by: None,
                        of: work("chat", Purpose::Query(0)),
                    },
                    asked,
                )]),
                reads: BTreeMap::from([(
                    "chat".to_owned(),
                    vec![
                        Read::Get(b"room/1".to_vec()),
                        scanned,
                        Read::Get(b"stray".to_vec()),
                    ],
                )]),
                ..Inside::default()
            }),
            wrote: Some(Wrote {
                writes: Arc::new(Writes {
                    programs: BTreeMap::from([("talk".to_owned(), rows)]),
                    ..Writes::default()
                }),
                stood: Arc::new(BTreeMap::from([("talk".to_owned(), stood)])),
                places: Arc::new(Places::new(BTreeMap::from([(
                    "chat".to_owned(),
                    "talk".to_owned(),
                )]))),
            }),
            slow: None,
        }
    }

    fn after_two_blocks() -> Every {
        let (mut known, every) = (known(), Every::new());
        for block in [a_block(), a_block()] {
            let counts = known.counts(&block);
            every.add(&block, counts);
        }
        every
    }

    pub(crate) fn wanted(lists: &[List], program: Option<&str>) -> Wanted {
        Wanted {
            lists: lists.iter().copied().collect(),
            program: program.map(str::to_owned),
        }
    }

    fn counted(lists: &[List], program: Option<&str>) -> Counted {
        let wanted = wanted(lists, program);
        after_two_blocks().told(Some(&wanted)).counted.unwrap()
    }

    #[test]
    fn every_block_adds_to_the_whole_its_parts_and_its_programs_most_time_first() {
        let row = |program: &str, runs: u64, own: u64, state: u64, instances: u64| {
            serde_json::json!({
                "program": program,
                "runs": runs,
                "own_us": own,
                "state_us": state,
                "blobs_us": 0,
                "queries_us": 0,
                "loading_us": 0,
                "parking_us": 0,
                "instances_us": instances,
            })
        };
        assert_eq!(
            serde_json::to_value(after_two_blocks().told(None)).unwrap(),
            serde_json::json!({
                "blocks": 2,
                "total_us": 4_000,
                "executing_us": 1_800,
                "committing_us": 1_600,
                "spread": [[88, 2]],
                "steps": [
                    {"within": "block", "step": "executing", "us": 1_800},
                    {"within": "block", "step": "committing", "us": 1_600},
                ],
                "programs": [
                    row("chat", 4, 1_000, 600, 100),
                    row("kernel/reads", 2, 1_600, 0, 0),
                ],
            })
        );
    }

    #[test]
    fn where_asked_the_same_blocks_are_told_by_kind_of_frame_run_and_question_and_by_table() {
        let all = [List::Frames, List::Runs, List::Questions, List::Tables];
        let counted = counted(&all, None);
        let told = counted.frames.unwrap();
        let frames: Vec<_> = told
            .iter()
            .map(|row| (row.came, row.kind.name.as_str(), row.frames, row.us))
            .collect();
        assert_eq!(
            frames,
            [
                (health::Came::Booked, "carry_on", 2, 1_400),
                (health::Came::Sent, "post", 2, 600),
                (health::Came::Sent, "#7", 4, 20),
            ]
        );
        assert_eq!(told[2].spread, [(bucket_of(5), 4)]);
        assert_eq!(told[2].kind.program, None);
        let told = counted.runs.unwrap();
        let runs: Vec<_> = told
            .iter()
            .map(|row| (row.kind.name.as_str(), row.runs, row.refused, row.own_us))
            .collect();
        assert_eq!(
            runs,
            [
                ("hook", 2, 0, 1_600),
                ("carry_on", 2, 2, 600),
                ("post", 2, 0, 400)
            ]
        );
        assert_eq!(told[1].spread, [(bucket_of(600), 2)]);
        let kind = Kind {
            program: Some("chat".to_owned()),
            call: Call::Query,
            name: "room".to_owned(),
        };
        assert_eq!(
            counted.questions.unwrap(),
            [health::Asked {
                by: None,
                kind,
                asked: 6,
                again: 2,
                anew: 2,
                us: 80,
                spread: vec![(bucket_of(1), 2), (bucket_of(15), 2), (bucket_of(24), 2)],
            }]
        );
        let table = |table: Option<&str>| Table {
            program: "chat".to_owned(),
            table: table.map(str::to_owned),
            ..Table::default()
        };
        assert_eq!(
            counted.tables.unwrap(),
            [
                Table {
                    scans: 2,
                    scanned: 6,
                    deleted: 2,
                    bytes: 22,
                    ..table(Some("room/seen/"))
                },
                Table {
                    gets: 2,
                    written: 2,
                    added: 2,
                    bytes: 20,
                    ..table(Some("room/"))
                },
                Table {
                    gets: 2,
                    ..table(None)
                },
            ]
        );
    }

    #[test]
    fn an_answer_holds_the_lists_asked_for_of_the_program_asked_for() {
        let told = counted(&[List::Runs], Some("kernel/reads"));
        assert_eq!(told.program.as_deref(), Some("kernel/reads"));
        let runs = told.runs.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind.program.as_deref(), Some("$reads"));
        assert_eq!(
            (told.frames, told.questions, told.tables),
            (None, None, None)
        );

        let told = counted(&[List::Frames, List::Tables], Some("chat"));
        let frames = told.frames.unwrap();
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert_eq!(told.tables.unwrap().len(), 3);
        assert_eq!((told.runs, told.questions), (None, None));

        let idle = counted(&[List::Runs, List::Tables], Some("task"));
        assert_eq!((idle.runs, idle.tables), (Some(vec![]), Some(vec![])));
    }

    #[test]
    fn a_program_is_named_where_any_list_holds_a_row_of_it_and_no_name_strangers_sent_to_is() {
        let every = Every::new();
        let mut known = known();
        let rows = BTreeMap::from([(b"9".to_vec(), Some(b"id".to_vec()))]);
        let block = Block {
            inside: Arc::new(Inside {
                frames: BTreeMap::from([(
                    (Came::Sent, work("chatt", Purpose::Op(7))),
                    Framed::default(),
                )]),
                questions: BTreeMap::from([(
                    Question {
                        by: Some("task".to_owned()),
                        of: work("chat", Purpose::Query(0)),
                    },
                    Asked::default(),
                )]),
                ..Inside::default()
            }),
            wrote: Some(Wrote {
                writes: Arc::new(Writes {
                    programs: BTreeMap::from([("$recent".to_owned(), rows)]),
                    ..Writes::default()
                }),
                stood: Arc::default(),
                places: Arc::new(Places::default()),
            }),
            ..a_block()
        };
        let counts = known.counts(&block);
        every.add(&block, counts);
        for named in ["chat", "task", "$recent"] {
            assert!(every.names(named), "{named}");
        }
        for unnamed in ["chatt", "files"] {
            assert!(!every.names(unnamed), "{unnamed}");
        }
    }
}
