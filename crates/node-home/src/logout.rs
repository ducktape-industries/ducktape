//! Whether what this account starts runs on once the account logs out: systemd ends a user's
//! processes with its last session unless the user lingers, which it may turn on for itself.
#[cfg(not(target_os = "macos"))]
pub(crate) fn systemd_runs_here() -> bool {
    std::path::Path::new("/run/systemd/system").is_dir()
}

#[cfg(not(target_os = "macos"))]
pub fn stops_at_logout() -> Option<String> {
    use crate::service::ran;

    if !systemd_runs_here() {
        return None;
    }
    let user = rustix::process::getuid().as_raw().to_string();
    let shown = ran(
        "loginctl",
        &["show-user", &user, "--property=Linger", "--value"],
    );
    settled(shown, || {
        ran("loginctl", &["--no-ask-password", "enable-linger", &user])
    })
}

#[cfg(target_os = "macos")]
pub fn stops_at_logout() -> Option<String> {
    None
}

#[cfg(any(not(target_os = "macos"), test))]
fn settled(
    shown: Result<String, String>,
    enable: impl FnOnce() -> Result<String, String>,
) -> Option<String> {
    let lingers = shown.is_ok_and(|shown| shown.trim() == "yes");
    if lingers {
        return None;
    }
    let why = enable().err()?;
    Some(format!(
        "it stops when this account logs out of this computer, since lingering could not be turned on: {why}"
    ))
}

#[cfg(test)]
mod tests {
    use super::settled;

    #[test]
    fn an_account_that_lingers_is_left_as_it_is() {
        let lingering = settled(Ok("yes\n".to_owned()), || panic!("it lingers already"));
        assert_eq!(lingering, None);
    }

    #[test]
    fn an_account_that_does_not_linger_or_is_not_known_yet_is_made_to() {
        for shown in [Ok("no\n".to_owned()), Err("no user 1000".to_owned())] {
            let mut enabled = 0;
            let settled = settled(shown, || {
                enabled += 1;
                Ok(String::new())
            });
            assert_eq!((settled, enabled), (None, 1));
        }
    }

    #[test]
    fn an_account_refused_lingering_is_told_its_node_stops_at_logout_and_why() {
        let refused = || Err("loginctl enable-linger 1000: Access denied".to_owned());
        let said = settled(Ok("no\n".to_owned()), refused).unwrap();
        assert!(said.contains("stops when this account logs out"), "{said}");
        assert!(said.contains("Access denied"), "{said}");
    }
}
