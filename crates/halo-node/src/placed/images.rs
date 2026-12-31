//! What compiling the code of this halo's slots left, kept under the halo's home, so a start maps it
//! as the node maps its programs': its pages are the file's, and nothing compiles twice.
use std::path::Path;

use abi::BlobId;
use runtime::{Code, Fault, Runtime, Side};

const FOLDER: &str = node_home::names::IMAGES;

pub(crate) fn load(
    runtime: &Runtime,
    home: &Path,
    code: &BlobId,
    module: &[u8],
) -> Result<Code, Fault> {
    let named = blob::name_of(code);
    runtime.load_kept(module, Side::Placed, &home.join(FOLDER), &named)
}

pub(crate) fn keep_only<'a>(home: &Path, running: impl Iterator<Item = (&'a Runtime, BlobId)>) {
    let (runtimes, codes): (Vec<&Runtime>, _) = running
        .map(|(runtime, code)| (runtime, blob::name_of(&code)))
        .unzip();
    Runtime::sweep_kept(&home.join(FOLDER), &runtimes, &codes);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use abi::HashKind;

    use super::*;
    use crate::placed::tenancy::Tenancy;

    const EMPTY: &[u8] = b"\0asm\x01\0\0\0";

    fn id(body: &[u8]) -> BlobId {
        blob::id_of(HashKind::Sha256, body).unwrap()
    }

    fn images(home: &Path) -> BTreeSet<(String, std::time::SystemTime)> {
        let Ok(engines) = fs::read_dir(home.join(FOLDER)) else {
            return BTreeSet::new();
        };
        engines
            .flat_map(|engine| fs::read_dir(engine.unwrap().path()).unwrap())
            .map(|file| {
                let file = file.unwrap();
                let made = file.metadata().unwrap().modified().unwrap();
                (file.file_name().into_string().unwrap(), made)
            })
            .collect()
    }

    #[test]
    fn a_slot_loaded_again_maps_the_image_its_first_load_left_and_only_what_runs_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let [first, again, other] =
            [(); 3].map(|()| Tenancy::new(&abi::role::halo::Given::default()));
        let (code, left) = (id(EMPTY), id(b"a code no slot runs now"));

        load(&first.runtime, home, &code, EMPTY).unwrap();
        let made = images(home);
        assert!(!made.is_empty(), "compiling left no image");
        load(&again.runtime, home, &code, EMPTY).unwrap();
        assert_eq!(images(home), made, "a second load compiled the code again");

        load(&other.runtime, home, &left, EMPTY).unwrap();
        assert!(images(home).len() > made.len());
        keep_only(home, [(&again.runtime, code)].into_iter());
        assert_eq!(images(home), made, "what no slot runs is still kept");

        keep_only(home, std::iter::empty());
        assert!(
            images(home).is_empty(),
            "a halo that runs nothing keeps images"
        );
    }
}
