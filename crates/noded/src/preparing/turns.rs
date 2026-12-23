//! Which code a lane's one process prepares. A turn goes to the maker that had the fewest blocks,
//! and among the codes it asked for to the one that had the fewest, so however many codes one
//! account has waiting, another account waits as if they were one. A turn lasts for twice what the
//! next in line had: each is longer than the ones before, and what ends does end beside what never
//! does or keeps dying. Only blocks another waited through count, since the rest cost nobody.
use std::collections::BTreeMap;

use abi::{AccountNumber, BlobId};

/// The account that asked for a code, none for the validators' vote.
pub(super) type Maker = Option<AccountNumber>;

/// The blocks a turn lasts at least while another waits: the notice the programs role gives a
/// change by an account before it lands.
const TURN: u64 = 60;

/// The blocks one had, and its place among those that had as many.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Had {
    blocks: u64,
    order: u64,
}

struct Line {
    had: Had,
    codes: BTreeMap<BlobId, Had>,
}

#[derive(Clone, Copy)]
struct Running {
    by: Maker,
    code: BlobId,
    had: u64,
    /// Since when another maker waits, and another code of the same one.
    beside_others: Option<u64>,
    beside_its_own: Option<u64>,
}

#[derive(Default)]
pub(super) struct Turns {
    lines: BTreeMap<Maker, Line>,
    running: Option<Running>,
    order: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Turn {
    Stays,
    Passes(Option<BlobId>),
}

fn is_over(since: Option<u64>, next: Option<Had>, height: u64) -> bool {
    since.zip(next).is_some_and(|(since, next)| {
        height.saturating_sub(since) >= TURN.max(next.blocks.saturating_mul(2))
    })
}

fn cost(since: Option<u64>, height: u64) -> u64 {
    since.map_or(0, |since| height.saturating_sub(since).max(1))
}

impl Turns {
    fn behind(&mut self, blocks: u64) -> Had {
        self.order += 1;
        Had {
            blocks,
            order: self.order,
        }
    }

    pub(super) fn ask(&mut self, by: Maker, code: BlobId) {
        let runs = self.running();
        let had = self.behind(0);
        let line = self.lines.entry(by).or_insert_with(|| Line {
            had,
            codes: BTreeMap::new(),
        });
        if runs != Some(code) {
            line.codes.entry(code).or_insert(had);
        }
    }

    pub(super) fn running(&self) -> Option<BlobId> {
        self.running.map(|runs| runs.code)
    }

    /// The code to prepare from `height` on, where that is another than runs.
    pub(super) fn at(&mut self, height: u64) -> Turn {
        if let Some(mut runs) = self.running {
            let (others, its_own) = (self.others_than(runs.by), self.of(runs.by));
            runs.beside_others = others.map(|_| runs.beside_others.unwrap_or(height));
            runs.beside_its_own = its_own.map(|_| runs.beside_its_own.unwrap_or(height));
            self.running = Some(runs);
            let passes = is_over(runs.beside_others, others, height)
                || is_over(runs.beside_its_own, its_own, height);
            if !passes {
                return Turn::Stays;
            }
            self.cut(height);
        }
        self.running = self.next(height);
        if self.running.is_none() {
            self.lines.clear();
        }
        Turn::Passes(self.running())
    }

    fn next(&mut self, height: u64) -> Option<Running> {
        let waiting = self.lines.iter_mut();
        let waiting = waiting.filter(|(_, line)| !line.codes.is_empty());
        let (by, line) = waiting.min_by_key(|(_, line)| line.had)?;
        let (&code, &had) = line.codes.iter().min_by_key(|(_, had)| **had)?;
        line.codes.remove(&code);
        let by = *by;
        Some(Running {
            by,
            code,
            had: had.blocks,
            beside_others: self.others_than(by).map(|_| height),
            beside_its_own: self.of(by).map(|_| height),
        })
    }

    fn others_than(&self, by: Maker) -> Option<Had> {
        let others = self.lines.iter().filter(|(maker, _)| **maker != by);
        let waiting = others.filter(|(_, line)| !line.codes.is_empty());
        waiting.map(|(_, line)| line.had).min()
    }

    fn of(&self, by: Maker) -> Option<Had> {
        self.lines.get(&by)?.codes.values().min().copied()
    }

    /// What ran gives its place up and pays for the blocks others waited through.
    fn leave(&mut self, height: u64) -> Option<Running> {
        let runs = self.running.take()?;
        let paid = self.lines.get(&runs.by).map_or(0, |line| line.had.blocks);
        let had = self.behind(paid.saturating_add(cost(runs.beside_others, height)));
        if let Some(line) = self.lines.get_mut(&runs.by) {
            line.had = had;
        }
        Some(runs)
    }

    /// The code whose process ended with nothing said of it waits for another turn.
    pub(super) fn cut(&mut self, height: u64) {
        let Some(runs) = self.leave(height) else {
            return;
        };
        let blocks = runs.had.saturating_add(cost(runs.beside_its_own, height));
        let had = self.behind(blocks);
        if let Some(line) = self.lines.get_mut(&runs.by) {
            line.codes.insert(runs.code, had);
        }
    }

    /// `code` waits no more, whoever asked for it; whether it ran.
    pub(super) fn forget(&mut self, code: &BlobId, height: u64) -> bool {
        let ran = self.running() == Some(*code);
        if ran {
            self.leave(height);
        }
        for line in self.lines.values_mut() {
            line.codes.remove(code);
        }
        ran
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOPELESS: u64 = u64::MAX;

    fn code(n: u16) -> BlobId {
        let mut digest = [0; 32];
        digest[..2].copy_from_slice(&n.to_be_bytes());
        BlobId::Sha256(digest)
    }

    #[derive(Clone, Copy)]
    struct Asked {
        by: Maker,
        from: u64,
        needs: u64,
    }

    fn asked(by: AccountNumber, from: u64, needs: u64) -> Asked {
        let by = Some(by);
        Asked { by, from, needs }
    }

    /// The height each code's process ended at, when it needs `needs` blocks on end.
    fn ended(codes: &[Asked], until: u64) -> Vec<Option<u64>> {
        let mut turns = Turns::default();
        let mut ended = vec![None; codes.len()];
        let mut since = 0;
        for height in 0..until {
            for (n, asked) in codes.iter().enumerate() {
                if asked.from == height {
                    turns.ask(asked.by, code(n as u16));
                }
            }
            let running = turns.running();
            if let Some(at) = (0..codes.len()).find(|at| Some(code(*at as u16)) == running)
                && height - since >= codes[at].needs
            {
                ended[at] = Some(height);
                turns.forget(&code(at as u16), height);
            }
            if let Turn::Passes(_) = turns.at(height) {
                since = height;
            }
        }
        ended
    }

    #[test]
    fn codes_that_end_within_a_turn_go_one_after_another_and_none_is_started_twice() {
        let codes = [
            asked(1, 0, 20),
            asked(2, 0, 20),
            asked(1, 1, 20),
            asked(2, 2, 20),
        ];
        assert_eq!(ended(&codes, 100), [Some(20), Some(40), Some(60), Some(80)]);
    }

    #[test]
    fn a_code_alone_is_never_cut() {
        assert_eq!(ended(&[asked(1, 0, 100_000)], 100_001), [Some(100_000)]);
    }

    #[test]
    fn one_makers_endless_codes_keep_another_maker_one_turn_at_most_however_many_and_how_old() {
        for (endless, from) in [(1, 1), (1_000, 1), (1_000, 3_000)] {
            let mut codes = vec![asked(1, 0, HOPELESS); endless];
            codes.push(asked(2, from, 20));
            let ended = ended(&codes, from + 200)[endless];
            assert!(ended <= Some(from + TURN + 20), "{endless} {from}");
            assert!(ended.is_some(), "{endless} {from}");
        }
    }

    #[test]
    fn a_maker_that_asked_for_what_ended_goes_behind_one_that_had_less() {
        let mut codes = vec![asked(1, 0, TURN - 1); 1_000];
        codes.push(asked(2, 1, TURN * 3));
        assert!(ended(&codes, TURN * 30)[1_000].is_some());
    }

    #[test]
    fn a_code_that_needs_many_turns_worth_ends_beside_any_that_never_do_whoever_asked() {
        for endless in [1, 5, 20] {
            for makers in [1, 2, 20] {
                let by = |n: u64| asked(n % makers, 0, HOPELESS);
                let mut codes: Vec<Asked> = (0..endless).map(by).collect();
                codes.push(asked(0, 0, TURN * 10));
                let ended = ended(&codes, 400_000);
                assert!(ended[endless as usize].is_some(), "{endless} {makers}");
            }
        }
    }

    #[test]
    fn a_code_that_needs_long_ends_beside_one_whose_process_keeps_dying() {
        for by in [Some(1), Some(2)] {
            let (dying, long) = (code(1), code(2));
            let mut turns = Turns::default();
            turns.ask(Some(1), dying);
            turns.ask(by, long);
            let mut since = 0;
            let ended = (0..TURN * 200).find(|height| {
                let running = turns.running();
                if running == Some(dying) {
                    turns.cut(*height);
                }
                let done = running == Some(long) && height - since >= TURN * 10;
                if let Turn::Passes(_) = turns.at(*height) {
                    since = *height;
                }
                done
            });
            assert!(ended.is_some(), "{by:?}");
        }
    }

    #[test]
    fn a_maker_that_takes_its_code_back_has_paid_for_it() {
        let mut turns = Turns::default();
        turns.ask(Some(1), code(1));
        turns.ask(Some(2), code(2));
        assert_eq!(turns.at(1), Turn::Passes(Some(code(1))));
        assert!(turns.forget(&code(1), 50));
        turns.ask(Some(1), code(3));
        assert_eq!(turns.at(50), Turn::Passes(Some(code(2))));
        turns.ask(Some(2), code(4));
        assert!(turns.forget(&code(2), 60));
        assert_eq!(turns.at(60), Turn::Passes(Some(code(4))));
    }
}
