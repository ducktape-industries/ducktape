//! What a pack's procedure says, as the founder's app is shown it, and what the founder says, as the
//! procedure hears it: two contracts that move apart, so each field is named on its way across.

use abi::founding as pack;

use crate::wire::setup;

pub(super) fn step(step: pack::Step) -> setup::Step {
    let pack::Step {
        title,
        caption,
        progress,
        about,
        parts,
    } = step;
    setup::Step {
        title,
        caption,
        progress: self::progress(progress),
        about,
        parts: parts.into_iter().map(part).collect(),
    }
}

fn part(part: pack::Part) -> setup::Part {
    let pack::Part {
        title,
        progress,
        kind,
    } = part;
    setup::Part {
        title,
        progress: self::progress(progress),
        kind,
    }
}

fn progress(progress: pack::Progress) -> setup::Progress {
    match progress {
        pack::Progress::Waiting => setup::Progress::Waiting,
        pack::Progress::Running => setup::Progress::Running,
        pack::Progress::Done => setup::Progress::Done,
        pack::Progress::Failed => setup::Progress::Failed,
    }
}

pub(super) fn input(input: pack::Input) -> setup::Input {
    let pack::Input {
        title,
        caption,
        kind,
    } = input;
    setup::Input {
        title,
        caption,
        kind: self::kind(kind),
    }
}

fn kind(kind: pack::InputKind) -> setup::InputKind {
    match kind {
        pack::InputKind::Text { default } => setup::InputKind::Text { default },
        pack::InputKind::Choose { choices, many } => setup::InputKind::Choose {
            choices: choices.into_iter().map(choice).collect(),
            many,
        },
        pack::InputKind::ModelAccount { node } => setup::InputKind::ModelAccount { node },
        pack::InputKind::Open { url, back } => setup::InputKind::Open { url, back },
        pack::InputKind::Secret => setup::InputKind::Secret,
    }
}

fn choice(choice: pack::Choice) -> setup::Choice {
    let pack::Choice {
        id,
        title,
        caption,
        chosen,
    } = choice;
    setup::Choice {
        id,
        title,
        caption,
        chosen,
    }
}

pub(super) fn reply(reply: setup::Reply) -> pack::Reply {
    match reply {
        setup::Reply::Text(text) => pack::Reply::Text(text),
        setup::Reply::Chosen(ids) => pack::Reply::Chosen(ids),
        setup::Reply::ModelAccount(made) => pack::Reply::ModelAccount(account(made)),
    }
}

fn account(account: setup::ModelAccount) -> pack::ModelAccount {
    let setup::ModelAccount {
        provider,
        name,
        base,
        kind,
        sealed,
    } = account;
    pack::ModelAccount {
        provider,
        name,
        base,
        kind,
        sealed,
    }
}

/// The level an app names is the setup channel's; a procedure is handed its own (`run_with`).
pub(super) fn named(named: setup::Named) -> pack::Named {
    let setup::Named {
        level: _,
        network,
        name,
    } = named;
    pack::Named {
        level: pack::LEVEL,
        network,
        name,
    }
}
