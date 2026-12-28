use super::*;
use crate::health::{Slowest, Step};

fn told<T: Tell>() -> (&'static str, &'static str) {
    (T::NAME, T::ROUTE)
}

#[test]
fn every_name_leads_a_carrier_to_the_route_its_tell_stands_at() {
    let tells = [
        told::<Network>(),
        told::<SlowBlocks>(),
        told::<Storage>(),
        told::<Traffic>(),
        told::<Catalog>(),
        told::<Pack>(),
        told::<Core>(),
        told::<CoreSource>(),
    ];
    assert_eq!(tells.map(|(name, _)| name), NAMES);
    for (name, at) in tells {
        assert_eq!(route(name).as_deref(), Some(at));
    }
    assert_eq!(
        route("told_later_2").as_deref(),
        Some("/v1/tells/told_later_2")
    );
}

#[test]
fn a_name_that_could_lead_anywhere_else_has_no_route() {
    for name in [
        "",
        ".",
        "..",
        "../submit",
        "..%2fsubmit",
        "storage/../../submit",
        "storage?since=1",
        "storage#",
        "storage ",
        "Storage",
        "st\u{f6}rage",
        "storage\n",
        "\\submit",
    ] {
        assert_eq!(route(name), None, "{name:?}");
    }
}

fn slow(height: u64) -> Slow {
    Slow {
        height,
        ..Slow::default()
    }
}

fn paged(asked: SlowBlocksAsk, slow: &[Slow]) -> (Vec<u64>, Option<u64>) {
    let page = SlowBlocksPage::default().of(&asked, slow);
    let heights = page.blocks.iter().map(|block| block.read().unwrap().height);
    (heights.collect(), page.next_before)
}

#[test]
fn slow_blocks_come_newest_first_and_a_page_says_what_the_next_one_lies_before() {
    let remembered = [slow(4), slow(9), slow(7), slow(7), slow(2), slow(12)];
    let asked = |before, limit| SlowBlocksAsk {
        since: 4,
        before,
        limit,
    };
    let first = paged(asked(Some(12), 2), &remembered);
    assert_eq!(first, (vec![9, 7], Some(7)));
    let rest = paged(asked(first.1, 2), &remembered);
    assert_eq!(rest, (vec![4], None));
    assert_eq!(paged(asked(None, 9), &remembered).0, [12, 9, 7, 4]);
    assert_eq!(paged(asked(None, 0), &remembered), (vec![], None));
}

#[test]
fn a_slow_block_names_a_kernel_namespace_as_the_node_shows_it() {
    let remembered = Slow {
        slowest: Some(Slowest {
            ms: 5,
            program: "$reads".to_owned(),
            position: 1,
            tx: "ab".to_owned(),
        }),
        commit_step: Some(Step {
            step: "merkleize".to_owned(),
            program: Some("$blobs".to_owned()),
            ms: 3,
        }),
        ..slow(1)
    };
    let as_answered: Slow =
        serde_json::from_value(serde_json::to_value(&remembered).unwrap()).unwrap();
    let told = SlowBlock::from(&remembered);
    assert_eq!(told.slowest.as_ref().unwrap().program, "kernel/reads");
    let step = told.commit_step.as_ref().unwrap();
    assert_eq!(step.program.as_deref(), Some("kernel/blobs"));
    assert_eq!(
        told,
        SlowBlock::from(&as_answered),
        "read back from /v1/health"
    );
}

#[test]
fn a_slow_block_keeps_the_bytes_views_read() {
    let block = SlowBlock {
        height: 1,
        slowest: Some(SlowestFrame {
            ms: 2,
            program: "p".to_owned(),
            position: 3,
            tx: "t".to_owned(),
        }),
        commit_step: Some(CommitStep {
            step: "s".to_owned(),
            program: None,
            ms: 4,
        }),
        ..SlowBlock::default()
    };
    let page = SlowBlocksPage {
        tip_height: 9,
        blocks: vec![Open::of(&block)],
        ..SlowBlocksPage::default()
    };
    let mut row = 1u64.to_le_bytes().to_vec();
    row.extend([0; 14 * 8]);
    row.push(1);
    row.extend(2u64.to_le_bytes());
    row.extend([1, 0, 0, 0, b'p', 3, 0, 0, 0, 1, 0, 0, 0, b't']);
    row.push(1);
    row.extend([1, 0, 0, 0, b's', 0]);
    row.extend(4u64.to_le_bytes());
    let mut bytes = vec![0; 3 * 8];
    bytes.extend(9u64.to_le_bytes());
    bytes.extend([0; 8]);
    bytes.extend([0, 0, 1, 0, 0, 0]);
    bytes.extend((row.len() as u32).to_le_bytes());
    bytes.extend(&row);
    assert_eq!(abi::encode(&page), bytes);
    row.extend([7; 8]);
    let grown = Open::<SlowBlock>::carried(row);
    assert_eq!(grown.read(), Some(block), "a row a later node grew");
}
