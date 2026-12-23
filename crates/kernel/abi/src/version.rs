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
        ]
        .map(|(number, name)| (number, name.to_owned()));
        assert_eq!(numbered, given);
    }
}
