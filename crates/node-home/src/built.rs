//! The build a binary was compiled from: the commit `DUCKTAPE_COMMIT` named at compile time and its
//! time (`DUCKTAPE_COMMIT_TIME`, in seconds), and the version `--version` prints with it.

use std::sync::LazyLock;

pub fn build_commit() -> Option<&'static str> {
    stamped_commit(option_env!("DUCKTAPE_COMMIT"))
}

pub fn build_time() -> Option<u64> {
    option_env!("DUCKTAPE_COMMIT_TIME").and_then(|time| time.parse().ok())
}

pub fn build_version() -> &'static str {
    static VERSION: LazyLock<String> =
        LazyLock::new(|| versioned(env!("CARGO_PKG_VERSION"), build_commit()));
    VERSION.as_str()
}

fn stamped_commit(stamped: Option<&'static str>) -> Option<&'static str> {
    stamped.filter(|commit| !commit.is_empty())
}

fn versioned(version: &str, commit: Option<&str>) -> String {
    match commit {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "3330199a7008ef0153b5d631836cf01376a67e63";

    #[test]
    fn a_stamped_commit_is_the_build_commit_and_the_version_names_it() {
        let commit = stamped_commit(Some(COMMIT));
        assert_eq!(commit, Some(COMMIT));
        assert_eq!(
            versioned("0.1.0", commit),
            "0.1.0 (3330199a7008ef0153b5d631836cf01376a67e63)"
        );
    }

    #[test]
    fn an_unstamped_or_empty_commit_is_no_commit_and_the_version_stands_alone() {
        assert_eq!(stamped_commit(None), None);
        assert_eq!(stamped_commit(Some("")), None);
        assert_eq!(versioned("0.1.0", None), "0.1.0");
    }
}
