//! Whether a Mac's firewall asks its person before another computer reaches a program here. It asks in a window of
//! macOS's own, which nothing here sees or words, so its person is told what to press before the program starts.
use std::path::Path;

/// Whether macOS has the person at this Mac allow that other computers reach `program`. Not where its firewall is off,
/// lets nobody in, or lets `program` in for the developer who signed it.
#[cfg(target_os = "macos")]
pub fn firewall_asks_about(program: &Path) -> bool {
    use crate::service::ran;

    const FIREWALL: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";
    const STANDING: [&str; 3] = ["--getglobalstate", "--getblockall", "--getallowsigned"];
    const SIGNED_BY_A_DEVELOPER: &str = "-R=anchor apple generic \
        and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
        and certificate leaf[field.1.2.840.113635.100.6.1.13] exists";
    let is_signed_by_a_developer = || {
        let program = program.display().to_string();
        ran(
            "/usr/bin/codesign",
            &["--verify", SIGNED_BY_A_DEVELOPER, &program],
        )
        .is_ok()
    };
    ran(FIREWALL, &STANDING).is_ok_and(|standing| asks(&standing, is_signed_by_a_developer))
}

#[cfg(not(target_os = "macos"))]
pub fn firewall_asks_about(_program: &Path) -> bool {
    false
}

#[cfg(any(target_os = "macos", test))]
fn asks(standing: &str, is_signed_by_a_developer: impl FnOnce() -> bool) -> bool {
    let is_on = standing.contains("Firewall is enabled");
    let lets_nobody_in = standing.contains("all non-essential incoming connections");
    let lets_signed_ones_in = standing.contains("downloaded signed software ENABLED");
    is_on && !lets_nobody_in && !(lets_signed_ones_in && is_signed_by_a_developer())
}

#[cfg(test)]
mod tests {
    use super::asks;

    const LETS_SIGNED_IN: &str = "Automatically allow built-in signed software ENABLED.\n\
        Automatically allow downloaded signed software ENABLED.\n";
    const LETS_NO_SIGNED_IN: &str = "Automatically allow built-in signed software ENABLED.\n\
        Automatically allow downloaded signed software DISABLED.\n";

    fn standing(firewall: &str, signed: &str) -> String {
        format!("{firewall}\n{signed}")
    }

    #[test]
    fn a_program_is_asked_about_unless_the_firewall_has_its_answer() {
        let on = "Firewall is enabled. (State = 1)\nFirewall has block all state set to disabled.";
        let off =
            "Firewall is disabled. (State = 0)\nFirewall has block all state set to disabled.";
        let shut = "Firewall is enabled. (State = 2)\n\
            Firewall is blocking all non-essential incoming connections.";
        for (firewall, signed, is_signed, asked) in [
            (on, LETS_SIGNED_IN, false, true),
            (on, LETS_SIGNED_IN, true, false),
            (on, LETS_NO_SIGNED_IN, true, true),
            (off, LETS_SIGNED_IN, false, false),
            (shut, LETS_SIGNED_IN, false, false),
        ] {
            let standing = standing(firewall, signed);
            assert_eq!(
                asks(&standing, || is_signed),
                asked,
                "{standing}{is_signed}"
            );
        }
    }

    #[test]
    fn a_firewall_that_says_nothing_asks_nothing() {
        assert!(!asks("", || false));
    }
}
