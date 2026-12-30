//! The protocol versions, oldest first. A change that alters how a block executes appends one
//! variant named for what it adds: its number is its place here, so no two changes share one. No
//! version needs an app's update: a program that ran below it goes on above it as it was.

macro_rules! versions {
    ($(#[$oldest:meta])* $first:ident = $number:literal, $($(#[$doc:meta])* $later:ident,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        #[repr(u64)]
        pub enum Version {
            $(#[$oldest])*
            $first = $number,
            $($(#[$doc])* $later,)*
        }

        impl Version {
            pub const ALL: &'static [Version] = &[Version::$first, $(Version::$later,)*];
        }
    };
}

versions! {
    /// What a network runs until its validators vote another.
    First = 2,
    /// `$bulk`, and the record of code the kernel refused to admit.
    Bulk,
    /// The answers to `$reads` from the epoch's validators alone, any of them.
    ValidatorsAnswer,
    /// A word a later build named, read and kept by its byte in what a block brings.
    OpenWords,
    /// A halo's word that it cannot run the code of a slot placed on it.
    Unrunnable,
    /// New code is tried before a role rests on it.
    Trial,
    /// What a waiting program is owed runs after what answered it, on a run of its own, and a rename
    /// leaves the program waiting.
    Settled,
    /// What a member's node and a listed halo run, told to their role programs.
    Running,
    /// `Fail` and `Unsigned`, the faults a node finds in a live room.
    RoomFaults,
    /// What a frame, a run and a block may spend, by the validators' vote.
    Limits,
    /// A read of `$reads` waits for its answer, however many blocks pass.
    UntilAnswered,
    /// What a network outgrows: the member cap and the block interval by the validators' vote,
    /// `Checked`, after which a room's commits stand for good, and the end of a read's custody.
    Growth,
    /// The programs role is told what became of the roster it scheduled.
    Told,
    /// New code is told of its upgrade and moves its program's data, as is every program that runs
    /// when this begins.
    Upgraded,
    /// The reply of a read comes in the frame that answers it, and its caller goes on at once.
    Replied,
    /// New code runs once a quorum of the validators signed that they prepared it.
    Prepared,
    /// A run pays for a blob by the bytes a node decodes for it, not by the piece.
    BytesDecoded,
    /// A body no block reads, which a member may let go of once storages have it.
    Stowed,
    /// What a live room's state may grow to and what one of its ticks may spend.
    RoomBounds,
    /// The id of a network founded with this names its first validators, so no other set is founded
    /// under it. One that runs already keeps its id, and gains nothing by voting this.
    Rooted,
    /// Programs whose changes need each other land as one, all of them or none.
    AsOne,
    Closed,
    /// A block's id is the digest of a heading of fixed size, which names its frames by one root: from
    /// the first epoch that opens after a block has run under it, and in a network founded with it from
    /// the block after genesis.
    Headed,
    /// What a block has no room to give waiting programs is given in turns, a line an account.
    Turns,
}

impl Version {
    pub const NEWEST: Version = Version::ALL[Version::ALL.len() - 1];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_keeps_the_number_it_was_given() {
        let numbered: Vec<_> = Version::ALL
            .iter()
            .map(|version| (*version as u64, format!("{version:?}")))
            .collect();
        let given = [
            (2, "First"),
            (3, "Bulk"),
            (4, "ValidatorsAnswer"),
            (5, "OpenWords"),
            (6, "Unrunnable"),
            (7, "Trial"),
            (8, "Settled"),
            (9, "Running"),
            (10, "RoomFaults"),
            (11, "Limits"),
            (12, "UntilAnswered"),
            (13, "Growth"),
            (14, "Told"),
            (15, "Upgraded"),
            (16, "Replied"),
            (17, "Prepared"),
            (18, "BytesDecoded"),
            (19, "Stowed"),
            (20, "RoomBounds"),
            (21, "Rooted"),
            (22, "AsOne"),
            (23, "Closed"),
            (24, "Headed"),
            (25, "Turns"),
        ]
        .map(|(number, name)| (number, name.to_owned()));
        assert_eq!(numbered, given);
    }
}
