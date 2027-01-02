//! What a computer that just joined a network says at its terminal: whether it comes back by itself,
//! whose it is, where the network lists it, what it cannot do yet, and why, and, where it does not come
//! back by itself, how long it runs and the command that starts it again.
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

/// What keeps the computer lent from now on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeptBy {
    /// The service manager, which starts it with the computer; why it would stop before, where it would.
    Service { stops_at_logout: Option<String> },
    /// The process at this terminal, while that lasts.
    ThisTerminal(ByHand),
    /// What was started and left to itself: it runs until the computer restarts, or stops before, and why.
    Itself {
        stops_at_logout: Option<String>,
        by_hand: ByHand,
    },
}

/// What a person does for a computer whose service manager does not start this by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByHand {
    /// The command that starts it again, as they type it.
    pub again: String,
    /// What has a service manager start it, where this computer has one: `NoManager::answers_once_they`.
    pub manager_answers_once_they: Option<&'static str>,
}

impl ByHand {
    fn told(&self, meanwhile: &str) -> [String; 3] {
        let (nothing, instead) = match self.manager_answers_once_they {
            None => (
                "Nothing on this computer starts Ducktape by itself",
                String::new(),
            ),
            Some(act) => (
                "Nothing starts Ducktape by itself from this login",
                format!(" To have it start with this computer, {act}, and run this line again."),
            ),
        };
        let told = format!("{nothing}{meanwhile}{instead} To start it again:");
        [told, String::new(), format!("  {}", self.again)]
    }
}

pub fn words(
    network: &str,
    computer: &str,
    lent: Lent,
    kept: &KeptBy,
    stands: &HaloStands,
) -> Vec<String> {
    let started = |lasts: &str, stops_at_logout: &Option<String>| match stops_at_logout {
        Some(why) => format!("Started, but {why}."),
        None => format!("Started, and it {lasts}."),
    };
    let (started, by_hand) = match kept {
        KeptBy::Service { stops_at_logout } => (
            Some(started("starts again with this computer", stops_at_logout)),
            None,
        ),
        KeptBy::ThisTerminal(by_hand) => {
            let meanwhile = format!(
                ", so it is running here. {network} reaches this computer until you close this terminal or press Ctrl-C."
            );
            (None, Some(by_hand.told(&meanwhile)))
        }
        KeptBy::Itself {
            stops_at_logout,
            by_hand,
        } => (
            Some(started(
                "runs until this computer restarts",
                stops_at_logout,
            )),
            Some(by_hand.told(".")),
        ),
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
    let mut lines: Vec<String> = started.into_iter().collect();
    lines.extend([String::new(), whose, next]);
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
    if let Some(by_hand) = by_hand {
        lines.push(String::new());
        lines.extend(by_hand);
    }
    lines
}

/// What the person at a Mac is told before its firewall asks them about `program`, which its window calls so.
pub fn press_allow(program: &str) -> String {
    format!("If macOS asks whether \"{program}\" can accept incoming connections, press Allow.")
}

/// What a computer says while its join waits for whoever the invite is for.
pub fn asks(network: &str, computer: &str, key: &[u8]) -> Vec<String> {
    let key = short(key);
    vec![
        format!("{computer} asks {network} to be the computer of whoever the invite is for."),
        format!(
            "Its key is {key}. Once they say yes to that key in {network}, this goes on by itself."
        ),
    ]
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

    fn by_service() -> KeptBy {
        KeptBy::Service {
            stops_at_logout: None,
        }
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
            words("home", "shed", Lent::Itself, &by_service(), &owned())[2..],
            [
                "shed is in home now, and it is yours.",
                "home lists it among your computers, with what runs on it and for whom.",
            ]
        );
    }

    #[test]
    fn a_full_node_is_told_what_it_keeps_and_that_it_is_a_computer_of_theirs_too() {
        assert_eq!(
            words("home", "shed", Lent::WithACopy, &by_service(), &owned())[2..],
            [
                "shed keeps a full copy of home now, and it is yours.",
                "home lists it among your computers, with what runs on it and for whom.",
            ]
        );
    }

    #[test]
    fn a_computer_that_joined_before_says_no_owner_since_the_line_may_be_anothers() {
        assert_eq!(
            words("home", "shed", Lent::Before, &by_service(), &owned())[2..],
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
            lacks: vec![lack(Capability::Command.as_str(), "this kernel is old")],
            ..owned()
        };
        assert_eq!(
            words("home", "shed", Lent::Itself, &by_service(), &asking),
            [
                "Started, and it starts again with this computer.",
                "",
                "shed is in home, and asks to be the computer of whoever the invite is for.",
                "Its key is abababab…abab. It does nothing until they say yes to that key in home.",
            ]
        );
        assert_eq!(
            words("home", "shed", Lent::Before, &by_service(), &asking)[2],
            "shed is in home, and waits for the account it asked to take it."
        );
    }

    #[test]
    fn a_computer_that_waits_to_be_let_in_says_who_lets_it_in_and_by_what_key() {
        assert_eq!(
            asks("home", "shed", &[0xab; 32]),
            [
                "shed asks home to be the computer of whoever the invite is for.",
                "Its key is abababab…abab. Once they say yes to that key in home, this goes on by itself.",
            ]
        );
    }

    #[test]
    fn a_computer_that_cannot_run_something_yet_is_told_what_and_why_and_to_run_the_line_again() {
        let told = |lacks| {
            let stands = HaloStands { lacks, ..owned() };
            let kept = KeptBy::Service {
                stops_at_logout: Some("it stops when this account logs out".to_owned()),
            };
            words("home", "oldbox", Lent::Itself, &kept, &stands)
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

    fn by_hand(manager_answers_once_they: Option<&'static str>) -> ByHand {
        ByHand {
            again: "~/.local/bin/halo join".to_owned(),
            manager_answers_once_they,
        }
    }

    #[test]
    fn a_computer_that_starts_nothing_by_itself_is_told_how_long_this_lasts_and_the_command_last() {
        let kept = KeptBy::ThisTerminal(by_hand(None));
        assert_eq!(
            words("home", "shed", Lent::Itself, &kept, &owned()),
            [
                "",
                "shed is in home now, and it is yours.",
                "home lists it among your computers, with what runs on it and for whom.",
                "",
                "Nothing on this computer starts Ducktape by itself, so it is running here. home reaches this computer until you close this terminal or press Ctrl-C. To start it again:",
                "",
                "  ~/.local/bin/halo join",
            ]
        );
        let lacks = vec![lack(Capability::Process.as_str(), "pasta is not installed")];
        let stands = HaloStands { lacks, ..owned() };
        let lines = words("home", "shed", Lent::Itself, &kept, &stands);
        assert_eq!(
            lines[4..6],
            [
                "Builds cannot run here yet: pasta is not installed.",
                "Once that is put right, run this line again.",
            ]
        );
        assert_eq!(lines.last().unwrap(), "  ~/.local/bin/halo join");
    }

    #[test]
    fn a_login_the_service_manager_does_not_answer_is_told_which_one_it_does() {
        let act = "log in to this account at this Mac's screen";
        let kept = KeptBy::ThisTerminal(by_hand(Some(act)));
        assert_eq!(
            words("home", "shed", Lent::Before, &kept, &owned())[4],
            "Nothing starts Ducktape by itself from this login, so it is running here. home reaches this computer until you close this terminal or press Ctrl-C. To have it start with this computer, log in to this account at this Mac's screen, and run this line again. To start it again:"
        );
    }

    #[test]
    fn what_was_left_to_itself_is_told_until_when_it_runs_and_the_command_that_starts_it_again() {
        let kept = |stops_at_logout: Option<&str>| KeptBy::Itself {
            stops_at_logout: stops_at_logout.map(str::to_owned),
            by_hand: by_hand(None),
        };
        let lines = words("home", "shed", Lent::WithACopy, &kept(None), &owned());
        assert_eq!(
            lines[0],
            "Started, and it runs until this computer restarts."
        );
        assert_eq!(
            lines[4..],
            [
                "",
                "Nothing on this computer starts Ducktape by itself. To start it again:",
                "",
                "  ~/.local/bin/halo join",
            ]
        );
        let stops = kept(Some("it stops when this account logs out"));
        assert_eq!(
            words("home", "shed", Lent::WithACopy, &stops, &owned())[0],
            "Started, but it stops when this account logs out."
        );
    }
}
