//! What the owner of this computer gave each program placed here, as the halo program keeps it: the one place
//! where what a program may do here is made up, never wider than the vote and this computer go.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use abi::BlobId;
use abi::open::Open;
use abi::role::halo::{
    Capability, GIVEN, GIVEN_BY_NAME, Given, GivenTo, Grants, Opened, PlacementId, Servers,
};

use crate::mesh::vouched::keyed;
use crate::{Seek, Sought};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Owners {
    /// Each program's own, by its name.
    Each(BTreeMap<String, GivenTo>),
    /// A halo program that keeps no row for each program gives all of them the powers its owner takes here,
    /// `anyones` beside, and says of none how far one goes.
    Together {
        takes: Vec<Capability>,
        anyones: Vec<Capability>,
    },
}

/// What the validators' vote lets a program ask for.
pub(super) struct Voted {
    pub(super) grants: Grants,
    pub(super) optional: Vec<Capability>,
}

/// What a slot's code is told it has, and what its asks are held to.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stands {
    pub(super) named: Vec<Capability>,
    pub(super) given: Given,
}

impl Owners {
    pub(super) fn gave(
        &self,
        program: &str,
        slot: PlacementId,
        voted: Voted,
        accepts: &[Capability],
    ) -> Stands {
        let Voted { grants, optional } = voted;
        match self {
            Owners::Each(rows) => {
                let row = rows.get(program).filter(|row| row.slot == slot);
                let given = row.and_then(|row| row.given.read()).unwrap_or_default();
                let voted = with_their_parts(grants.granted(&optional, &optional));
                let stands = |power: &Capability| voted.contains(power) && accepts.contains(power);
                let powers: Vec<Capability> = given.powers.into_iter().filter(stands).collect();
                let of_the_vote = |target: &String| grants.targets.contains(target);
                let given = Given {
                    targets: given.targets.into_iter().filter(of_the_vote).collect(),
                    powers: powers.clone(),
                    ..given
                };
                Stands {
                    named: powers,
                    given,
                }
            }
            Owners::Together { takes, anyones } => {
                let named = grants.granted(&optional, takes);
                let powers = with_their_parts(named.clone());
                let given = Given {
                    powers: powers.into_iter().chain(anyones.iter().copied()).collect(),
                    targets: grants.targets,
                    folders: vec![Opened {
                        path: "/".to_owned(),
                        writable: false,
                    }],
                    servers: Open::of(&Servers::Every),
                };
                Stands { named, given }
            }
        }
    }
}

/// These powers, and each that was a part of one of them before it had a name of its own.
pub(crate) fn with_their_parts(mut powers: Vec<Capability>) -> Vec<Capability> {
    let part_of = |power: &Capability| match power {
        Capability::Shell => Some(Capability::Confined),
        Capability::Lane => Some(Capability::Abroad),
        Capability::Submit | Capability::Process => Some(Capability::Upload),
        _ => None,
    };
    let parts: Vec<Capability> = powers.iter().filter_map(part_of).collect();
    powers.extend(parts);
    powers.sort();
    powers.dedup();
    powers
}

/// Where the halo program keeps what was given on `node`: whose rows they are, then one for each of `programs`.
pub(super) fn sought(node: &[u8], programs: &[String]) -> Vec<Seek> {
    let of_the_computer = keyed(GIVEN.as_bytes(), node);
    let rows = (programs.iter()).map(|program| keyed(&of_the_computer, program.as_bytes()));
    std::iter::once(GIVEN_BY_NAME.as_bytes().to_vec())
        .chain(rows)
        .map(|key| Seek { key, value: None })
        .collect()
}

/// The rows found there, where `code`, which the halo program runs, is the one that keeps them: another's are
/// nobody's word.
pub(super) fn rows(
    found: Vec<Sought>,
    programs: &[String],
    code: BlobId,
) -> Result<Option<BTreeMap<String, GivenTo>>, String> {
    let mut found = found.into_iter();
    let Some(Sought::Written(keeps)) = found.next() else {
        return Ok(None);
    };
    let keeps: BlobId = abi::decode(&keeps).map_err(|refusal| refusal.sentence)?;
    if keeps != code {
        return Ok(None);
    }
    let rows = (programs.iter().zip(found)).filter_map(|(program, found)| match found {
        Sought::Written(row) => Some((program.clone(), row)),
        Sought::Missing => None,
    });
    let read = rows.filter_map(|(program, row)| match read(&row) {
        Some(row) => Some((program, row)),
        None => {
            tracing::warn!(
                target: super::TARGET,
                event = "given_unreadable",
                %program,
                "what a computer's owner gave a program is written as this halo can't read it, so the program is given nothing here"
            );
            None
        }
    });
    Ok(Some(read.collect()))
}

fn read(row: &[u8]) -> Option<GivenTo> {
    abi::decode::<Open<GivenTo>>(row).ok()?.read()
}
