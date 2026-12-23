//! The protocol versions, oldest first. A change that alters how a block executes appends one
//! variant named for what it adds: its number is its place here, so no two changes share one.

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
        ]
        .map(|(number, name)| (number, name.to_owned()));
        assert_eq!(numbered, given);
    }
}
