//! Every ask a placed program can make of its halo: whose things it answers, the powers it takes, and what
//! of the program's `Given` it has to lie within. A halo answers no ask without a line here.
use crate::role::halo::{
    BLOBS, BLOBS_PUT, BLOBS_READ, CATALOG, Capability, FOLLOW, HALO_COUNTED, HEALTH,
    HEALTH_COUNTED, HOLD, HTTP, HTTP_NEXT, HTTP_OPEN, HTTP_PACE, HTTP_WHILE, LAND, LANE, LOCK, LOG,
    PLACEMENT, PROCESS, PROCESS_TAKES, PROVE, PROVE_CHANGES, PROVE_FROM, QUERY, QUERY_AS, QUERY_AT,
    QUERY_HERE, SECRETS, SUBMIT, WORKDIR,
};

use Capability::{
    Abroad, Command, Confined, Http, Lane, Loopback, Process, Secrets, Shell, Submit, Upload,
    Workdir,
};

/// The host ops a placed program's step is answered at once, in one name; every other ask is awaited.
pub const STEP: &str = "step";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    /// What the program awaits, or `STEP`.
    pub ask: &'static str,
    /// The first byte of its payload and that variant's name, where its variants are told apart.
    pub variant: Option<(u8, &'static str)>,
    pub answers: Whose,
    /// One of each of these. None is an ask every placed program may make.
    pub needs: &'static [&'static [Capability]],
    pub within: Within,
}

/// Whose things an ask reads or changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    ItsOwn,
    /// What everybody in the network may read, and what this computer writes there under its name.
    Network,
    /// What this computer does for every program placed there.
    Computer,
    /// The files, programs and servers of whoever started the halo there.
    Owner,
    /// Computers beyond the network.
    Outside,
}

/// What an ask has to lie within beside its powers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Within {
    Nothing,
    /// `Given::folders` hold all its env opens, and one that confines nothing takes `Capability::Shell`.
    Env,
    /// `Given::folders` hold all its steps read.
    Folders,
    /// `Given::servers`, where it names one of this computer's own.
    Servers,
    /// `Given::targets`.
    Targets,
    /// What the computer's owner approved of that command (`APPROVED`).
    Approval,
    /// `Capability::Abroad`, where it names the address to reach a computer at.
    Address,
}

impl Asked {
    /// The line of an ask by what it is awaited as and what it carries.
    pub fn of(ask: &str, payload: &[u8]) -> Option<&'static Asked> {
        let first = payload.first();
        (ASKS.iter()).find(|line| {
            let of_its_kind = |(tag, _): (u8, _)| first == Some(&tag);
            line.ask == ask && line.variant.is_none_or(of_its_kind)
        })
    }

    const fn whole(
        ask: &'static str,
        answers: Whose,
        needs: &'static [&'static [Capability]],
    ) -> Asked {
        Asked {
            ask,
            variant: None,
            answers,
            needs,
            within: Within::Nothing,
        }
    }

    const fn one(
        ask: &'static str,
        variant: (u8, &'static str),
        answers: Whose,
        needs: &'static [&'static [Capability]],
    ) -> Asked {
        Asked {
            variant: Some(variant),
            ..Asked::whole(ask, answers, needs)
        }
    }

    const fn within(self, within: Within) -> Asked {
        Asked { within, ..self }
    }
}

const ANYONES: &[&[Capability]] = &[];
const A_REQUEST: &[&[Capability]] = &[&[Http, Loopback]];
const A_WRITE: &[&[Capability]] = &[&[Submit]];
const AN_UPLOAD: &[&[Capability]] = &[&[Upload]];
const A_COMMAND: &[&[Capability]] = &[&[Confined, Shell]];
const AN_OPEN_COMMAND: &[&[Capability]] = &[&[Shell]];
const A_COMMANDS_UPLOAD: &[&[Capability]] = &[&[Confined, Shell], &[Upload]];
/// Its log is kept on the network as it ends, so no run of steps goes without `Upload`.
const A_RUN: &[&[Capability]] = &[&[Process], &[Upload]];
const ANY_OF_THEM: &[&[Capability]] = &[&[Process, Confined, Shell, Command]];
const AN_APPROVED_ONE: &[&[Capability]] = &[&[Command]];
const A_LANE: &[&[Capability]] = &[&[Lane]];
const A_LANE_ABROAD: &[&[Capability]] = &[&[Lane], &[Abroad]];
const ITS_FILES: &[&[Capability]] = &[&[Workdir]];
const ITS_SECRETS: &[&[Capability]] = &[&[Secrets]];

pub const ASKS: &[Asked] = &[
    Asked::one(STEP, (7, "BlobGet"), Whose::Network, ANYONES),
    Asked::one(STEP, (11, "Query"), Whose::Network, ANYONES),
    Asked::one(STEP, (14, "Output"), Whose::ItsOwn, ANYONES),
    Asked::one(STEP, (16, "Crypto"), Whose::ItsOwn, ANYONES),
    Asked::whole(PLACEMENT, Whose::ItsOwn, ANYONES),
    Asked::whole(HOLD, Whose::ItsOwn, ANYONES),
    Asked::whole(LOCK, Whose::ItsOwn, ANYONES),
    Asked::whole(LOG, Whose::ItsOwn, ANYONES),
    Asked::whole(FOLLOW, Whose::Network, ANYONES),
    Asked::whole(PROVE, Whose::Network, ANYONES),
    Asked::whole(PROVE_FROM, Whose::Network, ANYONES),
    Asked::whole(PROVE_CHANGES, Whose::Network, ANYONES),
    Asked::whole(QUERY, Whose::Network, ANYONES),
    Asked::whole(QUERY_AT, Whose::Network, ANYONES),
    Asked::whole(QUERY_HERE, Whose::Network, ANYONES),
    Asked::whole(QUERY_AS, Whose::Network, ITS_SECRETS),
    Asked::whole(CATALOG, Whose::Network, ANYONES),
    Asked::whole(HEALTH, Whose::Computer, ANYONES),
    Asked::whole(HEALTH_COUNTED, Whose::Computer, ANYONES),
    Asked::whole(HALO_COUNTED, Whose::Computer, ANYONES),
    Asked::whole(BLOBS_READ, Whose::Network, ANYONES),
    Asked::whole(BLOBS, Whose::Network, AN_UPLOAD),
    Asked::whole(BLOBS_PUT, Whose::Network, AN_UPLOAD),
    Asked::whole(SUBMIT, Whose::Network, A_WRITE).within(Within::Targets),
    Asked::whole(LAND, Whose::Network, A_WRITE).within(Within::Targets),
    Asked::whole(HTTP, Whose::Outside, A_REQUEST).within(Within::Servers),
    Asked::whole(HTTP_OPEN, Whose::Outside, A_REQUEST).within(Within::Servers),
    Asked::whole(HTTP_WHILE, Whose::Outside, A_REQUEST).within(Within::Servers),
    Asked::whole(HTTP_NEXT, Whose::Outside, A_REQUEST),
    Asked::whole(HTTP_PACE, Whose::Outside, A_REQUEST),
    Asked::whole(SECRETS, Whose::ItsOwn, ITS_SECRETS),
    Asked::one(WORKDIR, (0, "Read"), Whose::ItsOwn, ITS_FILES),
    Asked::one(WORKDIR, (1, "Write"), Whose::ItsOwn, ITS_FILES),
    Asked::one(WORKDIR, (2, "Walk"), Whose::ItsOwn, ITS_FILES),
    Asked::one(WORKDIR, (6, "Keep"), Whose::ItsOwn, ITS_FILES),
    Asked::one(WORKDIR, (7, "Delete"), Whose::ItsOwn, ITS_FILES),
    Asked::one(WORKDIR, (3, "ReadWithin"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(WORKDIR, (4, "WriteWithin"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(WORKDIR, (5, "WalkWithin"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(LANE, (0, "Open"), Whose::Outside, A_LANE).within(Within::Address),
    Asked::one(LANE, (1, "Write"), Whose::Outside, A_LANE),
    Asked::one(LANE, (2, "Finish"), Whose::Outside, A_LANE),
    Asked::one(LANE, (3, "Reset"), Whose::Outside, A_LANE),
    Asked::one(LANE, (4, "Send"), Whose::Outside, A_LANE),
    Asked::one(LANE, (5, "Route"), Whose::Outside, A_LANE),
    Asked::one(LANE, (6, "Unroute"), Whose::Outside, A_LANE),
    Asked::one(LANE, (7, "Pipe"), Whose::Outside, A_LANE),
    Asked::one(LANE, (8, "Read"), Whose::Outside, A_LANE),
    Asked::one(LANE, (9, "Keep"), Whose::Outside, A_LANE_ABROAD),
    Asked::one(LANE, (10, "Say"), Whose::Outside, A_LANE),
    Asked::one(LANE, (11, "Hear"), Whose::Outside, A_LANE),
    Asked::whole(PROCESS_TAKES, Whose::Computer, ANYONES),
    Asked::one(PROCESS, (0, "Run"), Whose::Owner, AN_OPEN_COMMAND),
    Asked::one(PROCESS, (1, "Start"), Whose::Owner, AN_OPEN_COMMAND),
    Asked::one(PROCESS, (2, "Next"), Whose::ItsOwn, ANY_OF_THEM),
    Asked::one(PROCESS, (3, "Stop"), Whose::ItsOwn, ANY_OF_THEM),
    Asked::one(PROCESS, (10, "NextFiles"), Whose::ItsOwn, ANY_OF_THEM),
    Asked::one(PROCESS, (11, "RunWithin"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (12, "StartWithin"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (13, "NextWithin"), Whose::ItsOwn, A_COMMAND),
    Asked::one(PROCESS, (14, "StopWithin"), Whose::ItsOwn, A_COMMAND),
    Asked::one(PROCESS, (15, "Held"), Whose::ItsOwn, ANY_OF_THEM),
    Asked::one(PROCESS, (16, "StartKept"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (17, "StartAsking"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (18, "Answer"), Whose::ItsOwn, A_COMMAND),
    Asked::one(PROCESS, (19, "PutAsked"), Whose::Network, A_COMMANDS_UPLOAD),
    Asked::one(PROCESS, (20, "Steps"), Whose::Owner, A_RUN).within(Within::Folders),
    Asked::one(PROCESS, (21, "RunIn"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (22, "KeptIn"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (23, "AskingIn"), Whose::Owner, A_COMMAND).within(Within::Env),
    Asked::one(PROCESS, (24, "AnswerIn"), Whose::ItsOwn, A_COMMAND),
    Asked::one(
        PROCESS,
        (25, "PutAskedIn"),
        Whose::Network,
        A_COMMANDS_UPLOAD,
    ),
    Asked::one(PROCESS, (26, "NextIn"), Whose::ItsOwn, A_COMMAND),
    Asked::one(PROCESS, (27, "StopIn"), Whose::ItsOwn, A_COMMAND),
    Asked::one(PROCESS, (28, "NextBeside"), Whose::ItsOwn, A_COMMAND),
    Asked::one(
        PROCESS,
        (29, "StartApproved"),
        Whose::Owner,
        AN_APPROVED_ONE,
    )
    .within(Within::Approval),
    Asked::one(
        PROCESS,
        (30, "WriteApproved"),
        Whose::ItsOwn,
        AN_APPROVED_ONE,
    ),
    Asked::one(
        PROCESS,
        (31, "ReadApproved"),
        Whose::ItsOwn,
        AN_APPROVED_ONE,
    ),
    Asked::one(
        PROCESS,
        (32, "HearApproved"),
        Whose::ItsOwn,
        AN_APPROVED_ONE,
    ),
    Asked::one(
        PROCESS,
        (33, "AnswerApproved"),
        Whose::ItsOwn,
        AN_APPROVED_ONE,
    ),
    Asked::one(PROCESS, (34, "Used"), Whose::Computer, ANY_OF_THEM),
    Asked::one(PROCESS, (35, "StepsThatRead"), Whose::Owner, A_RUN).within(Within::Folders),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use borsh::BorshSchema;
    use borsh::schema::{BorshSchemaContainer, Definition};

    use super::*;
    use crate::role::halo::{LaneAsk, ProcessAsk, WorkdirAsk};

    fn variants<T: BorshSchema>() -> BTreeSet<(u8, String)> {
        let schema = BorshSchemaContainer::for_type::<T>();
        let Some(Definition::Enum { variants, .. }) = schema.get_definition(schema.declaration())
        else {
            panic!("{} is no enum", schema.declaration());
        };
        (variants.iter())
            .map(|(tag, name, _)| (u8::try_from(*tag).unwrap(), name.clone()))
            .collect()
    }

    fn listed(ask: &str) -> BTreeSet<(u8, String)> {
        let lines = ASKS.iter().filter(|line| line.ask == ask);
        lines
            .map(|line| line.variant.unwrap())
            .map(|(tag, name)| (tag, name.to_owned()))
            .collect()
    }

    #[test]
    fn every_ask_a_program_can_make_has_its_line_by_name_and_number() {
        assert_eq!(listed(PROCESS), variants::<ProcessAsk>());
        assert_eq!(listed(WORKDIR), variants::<WorkdirAsk>());
        assert_eq!(listed(LANE), variants::<LaneAsk>());
    }

    #[test]
    fn an_ask_has_one_line_and_one_nobody_listed_has_none() {
        for (at, line) in ASKS.iter().enumerate() {
            let tag = line.variant.map(|(tag, _)| tag);
            let payload: Vec<u8> = tag.into_iter().collect();
            assert_eq!(Asked::of(line.ask, &payload), Some(line), "{line:?}");
            let same = |other: &&Asked| other.ask == line.ask && other.variant == line.variant;
            assert_eq!(ASKS.iter().position(|other| same(&other)), Some(at));
        }
        for (ask, payload) in [("screen", &[][..]), (PROCESS, &[]), (PROCESS, &[200])] {
            assert_eq!(Asked::of(ask, payload), None);
        }
    }

    #[test]
    fn what_reads_the_owners_things_or_reaches_out_takes_a_power() {
        for line in ASKS {
            let reaches_past_the_program = matches!(line.answers, Whose::Owner | Whose::Outside);
            assert!(
                !reaches_past_the_program || !line.needs.is_empty(),
                "{line:?}"
            );
            assert!(line.needs.iter().all(|any| !any.is_empty()), "{line:?}");
        }
    }
}
