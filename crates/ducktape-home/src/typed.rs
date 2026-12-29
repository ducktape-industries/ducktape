//! A command of ours as its person types it in another shell of theirs, printed for them to start again what ran.
use std::path::{Path, PathBuf};

/// `program` over `workspace` with `words`: the person's home stands as `~`, and the workspace is left out where the
/// program takes it by itself, in a shell that says nothing of a home of ours.
pub fn typed(program: &Path, workspace: &Path, words: &[String]) -> String {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    typed_from(
        home.map(PathBuf::from).as_deref(),
        program,
        workspace,
        words,
    )
}

fn typed_from(home: Option<&Path>, program: &Path, workspace: &Path, words: &[String]) -> String {
    let path = |path: &Path| {
        let beneath = home.and_then(|home| path.strip_prefix(home).ok());
        let beneath = beneath.filter(|beneath| !beneath.as_os_str().is_empty());
        match beneath {
            Some(beneath) => format!("~/{}", quoted(&beneath.display().to_string())),
            None => quoted(&path.display().to_string()),
        }
    };
    let is_usual = home.is_some_and(|home| crate::usual_root(home) == workspace);
    let mut typed = vec![path(program)];
    if !is_usual {
        typed.extend(["--workspace".to_owned(), path(workspace)]);
    }
    typed.extend(words.iter().map(|word| quoted(word)));
    typed.join(" ")
}

fn quoted(word: &str) -> String {
    let stands_for_itself =
        |letter: char| letter.is_ascii_alphanumeric() || "/._-+=:,@%".contains(letter);
    let is_plain = !word.is_empty() && word.chars().all(stands_for_itself);
    match is_plain {
        true => word.to_owned(),
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_home(program: &str, workspace: &str, words: &[&str]) -> String {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let home = Some(Path::new("/home/duck"));
        typed_from(home, Path::new(program), Path::new(workspace), &words)
    }

    #[test]
    fn the_usual_workspace_goes_unsaid_and_the_home_stands_as_a_person_types_it() {
        let halo = "/home/duck/.local/bin/halo";
        let usual = "/home/duck/.ducktape";
        assert_eq!(at_home(halo, usual, &[]), "~/.local/bin/halo");
        assert_eq!(
            at_home("/opt/bin/ducktape", usual, &["start"]),
            "/opt/bin/ducktape start"
        );
        assert_eq!(
            at_home(halo, "/srv/duck", &[]),
            "~/.local/bin/halo --workspace /srv/duck"
        );
        let nowhere = typed_from(None, Path::new(halo), Path::new(usual), &[]);
        assert_eq!(
            nowhere,
            "/home/duck/.local/bin/halo --workspace /home/duck/.ducktape"
        );
    }

    #[test]
    fn a_shell_reads_back_what_was_meant_whatever_a_name_holds() {
        let typed = at_home(
            "/home/duck/my bin/halo",
            "/home/duck/it's $HOME",
            &["--log", "info,halo=debug", "a b"],
        );
        assert_eq!(
            typed,
            r"~/'my bin/halo' --workspace ~/'it'\''s $HOME' --log info,halo=debug 'a b'"
        );
    }
}
