//! The files of a programs pack as its folder holds them. A pack this node downloads keeps each
//! program's code packed, beside its name (`chat.wasm.zst`): a founding reads them, and later
//! whoever adds an app, one code at a time. Everything else stands as the archive brought it, and so
//! does all of a folder a person names (`--programs`), so a file is read wherever it stands.
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read as _, Result, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

const CODE: &str = "wasm";
const PACKED: &str = "zst";
const PART: &str = "part";
const LEVEL: i32 = 3;

/// Where the pack's file `path` stands: under its own name, or packed beside it.
pub fn standing(path: &Path) -> PathBuf {
    let packed = beside(path, PACKED);
    let is_packed = !path.exists() && packed.is_file();
    match is_packed {
        true => packed,
        false => path.to_owned(),
    }
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    let standing = standing(path);
    let bytes = std::fs::read(&standing)?;
    match standing == path {
        true => Ok(bytes),
        false => zstd::decode_all(bytes.as_slice()),
    }
}

/// At most `len` bytes of the pack's file `path` from `offset`.
pub fn read_from(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>> {
    let is_packed = standing(path) != path;
    if is_packed {
        let whole = read(path)?;
        let from = offset.min(whole.len() as u64) as usize;
        let len = len.min((whole.len() - from) as u64) as usize;
        return Ok(whole[from..from + len].to_vec());
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let from = offset.min(size);
    let mut bytes = vec![0u8; len.min(size - from) as usize];
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The name a file of the folder is read by, whether it is packed or not.
pub fn named(file: &str) -> &str {
    let code = file.strip_suffix(".zst");
    code.filter(|code| is_code(Path::new(code))).unwrap_or(file)
}

/// Packs every code that stands plain in `folder`. Cut off at any moment, it leaves each of them
/// whole, plain or packed.
pub fn pack(folder: &Path) -> Result<()> {
    let mut plain = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if is_code(&path) {
            plain.push(path);
        }
    }
    let packed = host::one_a_core(&plain, |code| packed(code));
    packed.into_iter().collect()
}

fn packed(code: &Path) -> Result<()> {
    let part = beside(code, PART);
    let mut packing = File::create(&part)?;
    zstd::stream::copy_encode(File::open(code)?, &mut packing, LEVEL)?;
    disk::sync_all(&packing)?;
    std::fs::rename(&part, beside(code, PACKED))?;
    std::fs::remove_file(code)
}

fn is_code(path: &Path) -> bool {
    path.extension() == Some(OsStr::new(CODE))
}

fn beside(path: &Path, kind: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(kind);
    name.into()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{named, pack, read, read_from};

    const CODE: &[u8] = &[7; 5000];

    fn folder() -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("chat.wasm", CODE),
            ("bot.halo.wasm", CODE),
            ("chat.params", b"params".as_slice()),
        ] {
            std::fs::write(folder.path().join(name), bytes).unwrap();
        }
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_packed_folder_answers_every_file_by_the_name_it_had() {
        let folder = folder();
        let read_all = || {
            ["chat.wasm", "bot.halo.wasm", "chat.params"]
                .map(|name| read(&folder.path().join(name)).unwrap())
        };
        let before = read_all();
        pack(folder.path()).unwrap();
        let packed = ["bot.halo.wasm.zst", "chat.params", "chat.wasm.zst"];
        assert_eq!(names(folder.path()), packed);
        assert_eq!(read_all(), before);
        assert_eq!(
            packed.map(named),
            ["bot.halo.wasm", "chat.params", "chat.wasm"]
        );
        let missing = read(&folder.path().join("tour.wasm")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn packing_cut_off_between_two_steps_is_ended_by_the_next_one() {
        let folder = folder();
        let packed = zstd::encode_all(CODE, 0).unwrap();
        std::fs::write(folder.path().join("chat.wasm.zst"), packed).unwrap();
        std::fs::write(folder.path().join("bot.halo.wasm.part"), "half").unwrap();
        for _ in 0..2 {
            pack(folder.path()).unwrap();
            assert_eq!(
                names(folder.path()),
                ["bot.halo.wasm.zst", "chat.params", "chat.wasm.zst"]
            );
        }
    }

    #[test]
    fn a_part_of_a_file_is_the_same_plain_and_packed() {
        let folder = folder();
        let code = folder.path().join("chat.wasm");
        let long = CODE.len() as u64;
        let parts = || {
            [(0, 0), (0, 10), (long - 3, 10), (long, 1), (long + 1, 1)]
                .map(|(offset, len)| read_from(&code, offset, len).unwrap().len())
        };
        let plain = parts();
        assert_eq!(plain, [0, 10, 3, 0, 0]);
        pack(folder.path()).unwrap();
        assert_eq!(parts(), plain);
    }
}
