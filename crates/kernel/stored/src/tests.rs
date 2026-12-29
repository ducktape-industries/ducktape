use std::path::Path;

use super::*;

#[derive(BorshSerialize, BorshDeserialize)]
struct NoteOfLayout1 {
    height: u64,
}

#[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Note {
    height: u64,
    author: Option<String>,
}

impl Stored for NoteOfLayout1 {
    const RECORD: &'static str = "a note";
}

impl Stored for Note {
    const RECORD: &'static str = "a note";
    const LAYOUT: u32 = 2;

    fn older(layout: u32, body: &[u8]) -> Option<Result<Note, Refusal>> {
        match layout {
            1 => Some(abi::decode(body).map(|NoteOfLayout1 { height }| Note {
                height,
                author: None,
            })),
            _ => None,
        }
    }
}

fn note() -> Note {
    Note {
        height: 7,
        author: Some("ada".into()),
    }
}

#[test]
fn a_record_of_the_first_layout_is_its_bare_bytes() {
    let record = NoteOfLayout1 { height: 7 };
    assert_eq!(encode(&record), abi::encode(&record));
}

#[test]
fn a_release_with_a_grown_record_reads_the_one_an_older_release_wrote() {
    let written = encode(&NoteOfLayout1 { height: 7 });
    let read: Note = decode(&written).unwrap();
    assert_eq!((read.height, read.author), (7, None));
}

#[test]
fn a_record_of_the_newest_layout_reads_back_whole() {
    assert_eq!(decode::<Note>(&encode(&note())), Ok(note()));
}

#[test]
fn an_older_release_names_the_layout_it_cannot_read() {
    let refused = decode::<NoteOfLayout1>(&encode(&note())).map(|note| note.height);
    let unknown = Unread::Unknown {
        record: "a note",
        layout: 2,
        newest: 1,
    };
    assert_eq!(refused, Err(unknown));
}

#[test]
fn a_record_cut_short_is_damaged_not_of_another_layout() {
    let refused = decode::<Note>(&encode(&note())[..14]);
    assert!(
        matches!(refused, Err(Unread::Damaged { .. })),
        "{refused:?}"
    );
}

const RAISED: [&str; 3] = ["KeptFounding", "OverPacks", "OverStretches"];

#[test]
fn no_record_is_written_in_a_layout_the_core_before_cannot_read() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = here.ancestors().nth(3).unwrap();
    let mut folders = vec![root.join("crates"), root.join("bin")];
    let mut raised: Vec<String> = Vec::new();
    let mut records = 0;
    while let Some(folder) = folders.pop() {
        if folder == here {
            continue;
        }
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            match path.extension() {
                _ if path.is_dir() => folders.push(path),
                Some(extension) if extension == "rs" => {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let records_here = text.split("Stored for ").skip(1);
                    for record in records_here {
                        records += 1;
                        let body = record.split("\n}").next().unwrap();
                        if body.contains("const LAYOUT") {
                            let name = record.split([' ', '{']).next().unwrap();
                            raised.push(name.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    assert!(records > 0);
    raised.sort();
    assert_eq!(
        raised, RAISED,
        "a computer going back runs the core before this one, which cannot read a raised layout \
         (AGENTS.md, Live contracts)"
    );
}
