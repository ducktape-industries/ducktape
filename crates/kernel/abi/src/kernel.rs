//! The kernel's own asks of role programs, sent by the host alone: writes as `ProgramCall::Kernel`,
//! reads as `ProgramCall::KernelRead`. Each inner ask and reply keeps the tags it had inside the role
//! program's interface, so below the kernel activation the same bytes go as `Execute`/`Query`.

use crate::{BorshDeserialize, BorshSerialize, role};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Ask {
    Identity(identity::Ask),
    Awaits(awaits::Ask),
    Scheduler(scheduler::Ask),
    Ownership(ownership::Ask),
    Access(access::Ask),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Read {
    Programs(programs::Read),
    Identity(identity::Read),
    Awaits(awaits::Read),
    Scheduler(scheduler::Read),
    Validators(validators::Read),
}

impl Ask {
    pub fn role(&self) -> &'static str {
        match self {
            Ask::Identity(_) => role::IDENTITY,
            Ask::Awaits(_) => role::AWAITS,
            Ask::Scheduler(_) => role::SCHEDULER,
            Ask::Ownership(_) => role::OWNERSHIP,
            Ask::Access(_) => role::ACCESS,
        }
    }

    pub fn inner(&self) -> Vec<u8> {
        match self {
            Ask::Identity(ask) => crate::encode(ask),
            Ask::Awaits(ask) => crate::encode(ask),
            Ask::Scheduler(ask) => crate::encode(ask),
            Ask::Ownership(ask) => crate::encode(ask),
            Ask::Access(ask) => crate::encode(ask),
        }
    }
}

impl Read {
    pub fn role(&self) -> &'static str {
        match self {
            Read::Programs(_) => role::PROGRAMS,
            Read::Identity(_) => role::IDENTITY,
            Read::Awaits(_) => role::AWAITS,
            Read::Scheduler(_) => role::SCHEDULER,
            Read::Validators(_) => role::VALIDATORS,
        }
    }

    pub fn inner(&self) -> Vec<u8> {
        match self {
            Read::Programs(read) => crate::encode(read),
            Read::Identity(read) => crate::encode(read),
            Read::Awaits(read) => crate::encode(read),
            Read::Scheduler(read) => crate::encode(read),
            Read::Validators(read) => crate::encode(read),
        }
    }
}

pub mod programs {
    use crate::role::programs::Entry;
    use crate::{BorshDeserialize, BorshSerialize, ProgramId, Roles};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Read {
        At(u64) = 0,
        Roles = 4,
        Hooks(u64) = 5,
        Renames(u64) = 12,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Programs(Vec<Entry>) = 0,
        Roles(Roles) = 4,
        Hooks(Vec<ProgramId>) = 5,
        Renames(Vec<(ProgramId, ProgramId)>) = 9,
    }
}

pub mod identity {
    use crate::role::identity::AccountNumber;
    use crate::{BorshDeserialize, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Ask {
        RegisterProgram { program: ProgramId } = 0,
        RenameProgram { from: ProgramId, to: ProgramId } = 12,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Read {
        Account(Vec<u8>) = 0,
        OfProgram(ProgramId) = 1,
        Runs {
            program: ProgramId,
            account: AccountNumber,
        } = 4,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Account(Option<AccountNumber>) = 0,
    }
}

pub mod awaits {
    use crate::role::awaits::{Answer, Call, FrameId, Ticket, TicketRow};
    use crate::{BorshDeserialize, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Ask {
        Park {
            frame: FrameId,
            program: ProgramId,
            calls: Vec<Call>,
        } = 0,
        Resolve {
            ticket: Ticket,
            answer: Answer,
        } = 1,
        Close {
            frame: FrameId,
        } = 2,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Read {
        Ticket { ticket: Ticket } = 0,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Ticket(Option<TicketRow>) = 0,
    }
}

pub mod scheduler {
    use crate::role::scheduler::{Entry, EntryId};
    use crate::{BorshDeserialize, BorshSerialize, Receipt};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Ask {
        Ran { entry: EntryId, receipt: Receipt } = 2,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Read {
        Due {
            height: u64,
            after: Option<EntryId>,
            limit: Option<u32>,
        } = 0,
        Entry {
            id: EntryId,
        } = 1,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Due {
            entries: Vec<Entry>,
            next: Option<EntryId>,
        } = 0,
        Entry(Option<Entry>) = 1,
    }
}

pub mod ownership {
    use crate::role::ownership::Guard;
    use crate::{BorshDeserialize, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Ask {
        Guard(Guard) = 0,
    }
}

pub mod access {
    use crate::role::access::{Need, Party};
    use crate::{BorshDeserialize, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Ask {
        Check {
            program: ProgramId,
            actor: Vec<Party>,
            needs: Vec<Need>,
        } = 0,
    }
}

pub mod validators {
    use crate::role::validators::Member;
    use crate::{BorshDeserialize, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Read {
        Validators = 0,
        Members = 1,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Validators(Vec<Vec<u8>>) = 0,
        Members(Vec<Member>) = 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role;

    #[test]
    fn every_kernel_ask_is_the_bytes_its_role_interface_carried() {
        let program = "owner/p".to_owned();
        let register = identity::Ask::RegisterProgram {
            program: program.clone(),
        };
        let registered = role::identity::Op::RegisterProgram {
            program: program.clone(),
        };
        assert_eq!(crate::encode(&register), crate::encode(&registered));
        let renamed = identity::Ask::RenameProgram {
            from: program.clone(),
            to: "owner/q".to_owned(),
        };
        let was = role::identity::Op::RenameProgram {
            from: program.clone(),
            to: "owner/q".to_owned(),
        };
        assert_eq!(crate::encode(&renamed), crate::encode(&was));
        assert_eq!(
            crate::encode(&identity::Read::Account(vec![7])),
            crate::encode(&role::identity::Query::Account(vec![7]))
        );
        assert_eq!(
            crate::encode(&identity::Read::OfProgram(program.clone())),
            crate::encode(&role::identity::Query::OfProgram(program.clone()))
        );
        assert_eq!(
            crate::encode(&identity::Read::Runs {
                program: program.clone(),
                account: 3
            }),
            crate::encode(&role::identity::Query::Runs {
                program: program.clone(),
                account: 3
            })
        );
        for height in [0, 9] {
            assert_eq!(
                crate::encode(&programs::Read::At(height)),
                crate::encode(&role::programs::Query::At(height))
            );
            assert_eq!(
                crate::encode(&programs::Read::Hooks(height)),
                crate::encode(&role::programs::Query::Hooks(height))
            );
            assert_eq!(
                crate::encode(&programs::Read::Renames(height)),
                crate::encode(&role::programs::Query::Renames(height))
            );
        }
        assert_eq!(
            crate::encode(&programs::Read::Roles),
            crate::encode(&role::programs::Query::Roles)
        );
        assert_eq!(
            crate::encode(&awaits::Ask::Close { frame: 4 }),
            crate::encode(&role::awaits::Op::Close { frame: 4 })
        );
        let calls = || {
            vec![role::awaits::Call {
                ticket: 7,
                target: "egress".to_owned(),
            }]
        };
        let park = awaits::Ask::Park {
            frame: 2,
            program: program.clone(),
            calls: calls(),
        };
        let was = role::awaits::Op::Park {
            frame: 2,
            program: program.clone(),
            calls: calls(),
        };
        assert_eq!(crate::encode(&park), crate::encode(&was));
        let refused = crate::Refusal::new("unauthorized", "not yours");
        for answer in [Ok(b"pong".to_vec()), Err(refused)] {
            let resolve = awaits::Ask::Resolve {
                ticket: 7,
                answer: answer.clone(),
            };
            let was = role::awaits::Op::Resolve { ticket: 7, answer };
            assert_eq!(crate::encode(&resolve), crate::encode(&was));
        }
        let receipt = || crate::Receipt {
            program: "mark".to_owned(),
            outcome: crate::Outcome::Rejected(crate::Refusal::new("unauthorized", "not yours")),
            events: Vec::new(),
            nested: vec![crate::Receipt {
                program: "inner".to_owned(),
                outcome: crate::Outcome::Applied {
                    output: b"out".to_vec(),
                },
                events: Vec::new(),
                nested: Vec::new(),
            }],
        };
        let ran = scheduler::Ask::Ran {
            entry: 9,
            receipt: receipt(),
        };
        let was = role::scheduler::Op::Ran {
            entry: 9,
            receipt: receipt(),
        };
        assert_eq!(crate::encode(&ran), crate::encode(&was));
        let guard = || role::ownership::Guard {
            program: program.clone(),
            origin: crate::Origin::Program("owner/q".to_owned()),
            sender: Some(crate::Principal::Account(3)),
            writes: Vec::new(),
        };
        assert_eq!(
            crate::encode(&ownership::Ask::Guard(guard())),
            crate::encode(&role::ownership::Op::Guard(guard()))
        );
        assert_eq!(
            crate::encode(&awaits::Read::Ticket { ticket: 5 }),
            crate::encode(&role::awaits::Query::Ticket { ticket: 5 })
        );
        let due = scheduler::Read::Due {
            height: 1,
            after: Some(2),
            limit: Some(3),
        };
        let was = role::scheduler::Query::Due {
            height: 1,
            after: Some(2),
            limit: Some(3),
        };
        assert_eq!(crate::encode(&due), crate::encode(&was));
        assert_eq!(
            crate::encode(&scheduler::Read::Entry { id: 6 }),
            crate::encode(&role::scheduler::Query::Entry { id: 6 })
        );
        let check = access::Ask::Check {
            program: program.clone(),
            actor: vec![role::access::Party::Account(3)],
            needs: Vec::new(),
        };
        let was = role::access::Op::Check {
            program: program.clone(),
            actor: vec![role::access::Party::Account(3)],
            needs: Vec::new(),
        };
        assert_eq!(crate::encode(&check), crate::encode(&was));
        assert_eq!(
            crate::encode(&validators::Read::Members),
            crate::encode(&role::validators::Query::Members)
        );
        assert_eq!(
            crate::encode(&validators::Read::Validators),
            crate::encode(&role::validators::Query::Validators)
        );
    }

    #[test]
    fn every_kernel_reply_is_the_bytes_its_role_interface_answered() {
        let program = "owner/p".to_owned();
        assert_eq!(
            crate::encode(&identity::Reply::Account(Some(3))),
            crate::encode(&role::identity::Reply::Account(Some(3)))
        );
        assert_eq!(
            crate::encode(&programs::Reply::Hooks(vec![program.clone()])),
            crate::encode(&role::programs::Reply::Hooks(vec![program.clone()]))
        );
        let renames = vec![(program.clone(), "owner/q".to_owned())];
        assert_eq!(
            crate::encode(&programs::Reply::Renames(renames.clone())),
            crate::encode(&role::programs::Reply::Renames(renames))
        );
        assert_eq!(
            crate::encode(&programs::Reply::Programs(Vec::new())),
            crate::encode(&role::programs::Reply::Programs(Vec::new()))
        );
        assert_eq!(
            crate::encode(&programs::Reply::Roles(crate::Roles::default())),
            crate::encode(&role::programs::Reply::Roles(crate::Roles::default()))
        );
        assert_eq!(
            crate::encode(&awaits::Reply::Ticket(None)),
            crate::encode(&role::awaits::Reply::Ticket(None))
        );
        assert_eq!(
            crate::encode(&scheduler::Reply::Entry(None)),
            crate::encode(&role::scheduler::Reply::Entry(None))
        );
        let due = scheduler::Reply::Due {
            entries: Vec::new(),
            next: Some(4),
        };
        let was = role::scheduler::Reply::Due {
            entries: Vec::new(),
            next: Some(4),
        };
        assert_eq!(crate::encode(&due), crate::encode(&was));
        assert_eq!(
            crate::encode(&validators::Reply::Validators(vec![vec![1]])),
            crate::encode(&role::validators::Reply::Validators(vec![vec![1]]))
        );
        assert_eq!(
            crate::encode(&validators::Reply::Members(Vec::new())),
            crate::encode(&role::validators::Reply::Members(Vec::new()))
        );
    }
}
