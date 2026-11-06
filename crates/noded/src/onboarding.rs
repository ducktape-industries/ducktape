//! The onboarding a programs pack carries in `onboarding/`: the files an app's Start seeds a new
//! network with, read once with the pack and answered a page at a time, in path order.
use std::path::Path;

use crate::wire::{OnboardingAsk, OnboardingFile, OnboardingPage};
use crate::{Error, Result};

const FOLDER: &str = "onboarding";

pub fn read(pack: &Path) -> Result<Vec<OnboardingFile>> {
    let root = pack.join(FOLDER);
    let mut files = Vec::new();
    if root.is_dir() {
        listed(&root, "", &mut files)?;
    }
    files.sort_by(|one, other| one.path.cmp(&other.path));
    Ok(files)
}

fn listed(folder: &Path, under: &str, files: &mut Vec<OnboardingFile>) -> Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|name| {
            let name = name.to_string_lossy();
            Error::Setup(format!("the onboarding file {name} is not named in UTF-8"))
        })?;
        let path = match under {
            "" => name,
            under => format!("{under}/{name}"),
        };
        let is_folder = entry.file_type()?.is_dir();
        if is_folder {
            listed(&entry.path(), &path, files)?;
        } else {
            let bytes = std::fs::read(entry.path())?;
            files.push(OnboardingFile { path, bytes });
        }
    }
    Ok(())
}

pub fn page(files: &[OnboardingFile], asked: &OnboardingAsk) -> OnboardingPage {
    let start = match &asked.after {
        Some(after) => files.partition_point(|file| file.path <= *after),
        None => 0,
    };
    let page: Vec<OnboardingFile> = (files.iter().skip(start))
        .take(asked.limit as usize)
        .cloned()
        .collect();
    let more = start + page.len() < files.len();
    let next = page.last().filter(|_| more).map(|last| last.path.clone());
    OnboardingPage { files: page, next }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack() -> tempfile::TempDir {
        let pack = tempfile::tempdir().unwrap();
        let root = pack.path().join(FOLDER);
        std::fs::create_dir_all(root.join("tools")).unwrap();
        std::fs::write(root.join("onboarding.toml"), "room = \"founders\"").unwrap();
        std::fs::write(root.join("tools/write.toml"), "w").unwrap();
        std::fs::write(root.join("tools/bash.toml"), "b").unwrap();
        pack
    }

    #[test]
    fn the_onboarding_is_every_file_under_its_folder_in_path_order() {
        let pack = pack();
        let files = read(pack.path()).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            ["onboarding.toml", "tools/bash.toml", "tools/write.toml"]
        );
        assert_eq!(files[1].bytes, b"b");
    }

    #[test]
    fn pages_follow_each_other_from_the_last_path_until_none_is_left() {
        let pack = pack();
        let files = read(pack.path()).unwrap();
        let first = page(
            &files,
            &OnboardingAsk {
                after: None,
                limit: 2,
            },
        );
        assert_eq!(first.files.len(), 2);
        assert_eq!(first.next.as_deref(), Some("tools/bash.toml"));
        let after = first.next;
        let second = page(&files, &OnboardingAsk { after, limit: 2 });
        let paths: Vec<&str> = second.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["tools/write.toml"]);
        assert_eq!(second.next, None);
    }

    #[test]
    fn a_pack_without_onboarding_answers_no_files() {
        let pack = tempfile::tempdir().unwrap();
        assert!(read(pack.path()).unwrap().is_empty());
    }
}
