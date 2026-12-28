//! What a computer that just joined a network says at its terminal: whether it comes back by itself,
//! whose it is, where the network lists it, and what it cannot do yet, and why.
use abi::role::halo::Capability;

use crate::HaloStands;

/// What a computer brought to the network it joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lent {
    /// Itself alone.
    Itself,
    /// Itself, and a full copy of the network on it.
    WithACopy,
    /// What an earlier start brought already, by whichever invite that was.
    Before,
}

pub fn words(
    network: &str,
    computer: &str,
    lent: Lent,
    stops_at_logout: Option<String>,
    stands: &HaloStands,
) -> Vec<String> {
    let started = match stops_at_logout {
        Some(why) => format!("Started, but {why}."),
        None => "Started, and it starts again with this computer.".to_owned(),
    };
    let here = match lent {
        Lent::Itself | Lent::Before => format!("{computer} is in {network}"),
        Lent::WithACopy => format!("{computer} keeps a full copy of {network}"),
    };
    let key = short(&stands.key);
    let asked =
        format!("Its key is {key}. It does nothing until they say yes to that key in {network}.");
    let (whose, next) = match (stands.owned, lent) {
        (true, Lent::Before) => (
            format!("{here}."),
            format!("{network} lists whose it is and what runs on it."),
        ),
        (true, Lent::Itself | Lent::WithACopy) => (
            format!("{here} now, and it is yours."),
            format!("{network} lists it among your computers, with what runs on it and for whom."),
        ),
        (false, Lent::Before) => (
            format!("{here}, and waits for the account it asked to take it."),
            asked,
        ),
        (false, Lent::Itself | Lent::WithACopy) => (
            format!("{here}, and asks to be the computer of whoever the invite is for."),
            asked,
        ),
    };
    let mut lines = vec![started, String::new(), whose, next];
    let why = |lacked: Capability| {
        let told = |(grant, _): &&(String, String)| grant == lacked.as_str();
        stands.lacks.iter().find(told).map(|(_, why)| why)
    };
    let (shell, builds) = (why(Capability::Shell), why(Capability::Process));
    let cannot = match shell == builds {
        true => vec![("Commands and builds", shell)],
        false => vec![("Builds", builds), ("Commands kept to a folder", shell)],
    };
    let told: Vec<String> = (cannot.into_iter())
        .filter_map(|(what, why)| Some(format!("{what} cannot run here yet: {}.", why?)))
        .collect();
    if !told.is_empty() {
        lines.push(String::new());
        lines.extend(told);
        lines.push("Once that is put right, run this line again.".to_owned());
    }
    lines
}

/// A key as the network's own pages show it, to compare by eye.
fn short(key: &[u8]) -> String {
    let hex = abi::hex(key);
    let (starts, ends) = (hex.get(..8), hex.get(hex.len().saturating_sub(4)..));
    format!(
        "{}…{}",
        starts.unwrap_or_default(),
        ends.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lack(grant: &str, why: &str) -> (String, String) {
        (grant.to_owned(), why.to_owned())
    }

    fn owned() -> HaloStands {
        HaloStands {
            key: vec![0xab; 32],
            owned: true,
            lacks: Vec::new(),
        }
    }

    #[test]
    fn a_computer_its_owners_invite_brought_is_told_it_is_theirs_and_where_it_is_listed() {
        assert_eq!(
            words("home", "shed", Lent::Itself, None, &owned())[2..],
            [
                "shed is in home now, and it is yours.",
                "home lists it among your computers, with what runs on it and for whom.",
            ]
        );
    }

    #[test]
    fn a_full_node_is_told_what_it_keeps_and_that_it_is_a_computer_of_theirs_too() {
        assert_eq!(
            words("home", "shed", Lent::WithACopy, None, &owned())[2..],
            [
                "shed keeps a full copy of home now, and it is yours.",
                "home lists it among your computers, with what runs on it and for whom.",
            ]
        );
    }

    #[test]
    fn a_computer_that_joined_before_says_no_owner_since_the_line_may_be_anothers() {
        assert_eq!(
            words("home", "shed", Lent::Before, None, &owned())[2..],
            [
                "shed is in home.",
                "home lists whose it is and what runs on it.",
            ]
        );
    }

    #[test]
    fn a_computer_that_can_run_anything_and_still_asks_is_told_who_takes_it_and_by_what_key() {
        let asking = HaloStands {
            owned: false,
            lacks: vec![lack("screen", "it was handed no display")],
            ..owned()
        };
        assert_eq!(
            words("home", "shed", Lent::Itself, None, &asking),
            [
                "Started, and it starts again with this computer.",
                "",
                "shed is in home, and asks to be the computer of whoever the invite is for.",
                "Its key is abababab…abab. It does nothing until they say yes to that key in home.",
            ]
        );
        assert_eq!(
            words("home", "shed", Lent::Before, None, &asking)[2],
            "shed is in home, and waits for the account it asked to take it."
        );
    }

    #[test]
    fn a_computer_that_cannot_run_something_yet_is_told_what_and_why_and_to_run_the_line_again() {
        let told = |lacks| {
            let stands = HaloStands { lacks, ..owned() };
            let stops = Some("it stops when this account logs out".to_owned());
            words("home", "oldbox", Lent::Itself, stops, &stands)
        };
        let again = "Once that is put right, run this line again.";
        let bubblewrap = "bubblewrap is not installed: install the package bubblewrap";
        let lines = told(vec![lack(Capability::Process.as_str(), bubblewrap)]);
        assert_eq!(
            lines[0],
            "Started, but it stops when this account logs out."
        );
        assert_eq!(
            lines[4..],
            [
                "",
                "Builds cannot run here yet: bubblewrap is not installed: install the package bubblewrap.",
                again,
            ]
        );
        let kernel = "this kernel offers no Landlock";
        let both =
            [Capability::Process, Capability::Shell].map(|grant| lack(grant.as_str(), kernel));
        assert_eq!(
            told(both.to_vec())[4..],
            [
                "",
                "Commands and builds cannot run here yet: this kernel offers no Landlock.",
                again,
            ]
        );
        let pasta = "pasta is not installed";
        let old = "this kernel's Landlock is ABI 4";
        let shell = lack(Capability::Shell.as_str(), old);
        let commands =
            "Commands kept to a folder cannot run here yet: this kernel's Landlock is ABI 4.";
        assert_eq!(told(vec![shell.clone()])[4..], ["", commands, again]);
        assert_eq!(
            told(vec![lack(Capability::Process.as_str(), pasta), shell])[4..],
            [
                "",
                "Builds cannot run here yet: pasta is not installed.",
                commands,
                again,
            ]
        );
    }
}
