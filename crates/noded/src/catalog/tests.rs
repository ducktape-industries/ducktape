use super::Catalog;
use crate::Founding;

const FOUNDING: &str = "network = \"n\"\ntime = 0\nepoch_length = 4\nblock_time_ms = 1000\n\
     hooks = [\"activity\"]\n\
     [[validators]]\nkey = \"00\"\n\
     [[programs]]\nid = \"programs\"\ncode = \"programs.wasm\"\nroles = [\"programs\"]\n\
     [[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\n\
     [[programs]]\nid = \"activity\"\ncode = \"activity.wasm\"\n";

const CATALOG: &str = "[[programs]]\nid = \"programs\"\ncode = \"programs.wasm\"\nroles = [\"programs\"]\ntitle = \"Programs\"\nsummary = \"s\"\n\
     [[programs]]\nid = \"chat\"\ncode = \"chat.wasm\"\nroles = [\"chat\"]\ntitle = \"Chat\"\nsummary = \"s\"\n\
     [[programs]]\nid = \"activity\"\ncode = \"activity.wasm\"\ntitle = \"Activity\"\nsummary = \"s\"\n\
     [[programs]]\nid = \"o/sessions\"\ncode = \"sessions.wasm\"\nroles = [\"sessions\"]\ntitle = \"Sessions\"\nsummary = \"s\"\n\
     [[programs]]\nid = \"o/town\"\ncode = \"town.wasm\"\nparams = \"town.params\"\ntitle = \"Town\"\nsummary = \"s\"\nneeds = [\"o/sessions\", \"chat\"]\n\
     [[programs]]\nid = \"lens\"\ncode = \"lens_view.wasm\"\nview = true\ntitle = \"Lens\"\nsummary = \"s\"\n";

fn folder(catalog: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("founding.toml"), FOUNDING).unwrap();
    std::fs::write(dir.path().join("catalog.toml"), catalog).unwrap();
    for name in [
        "programs",
        "chat",
        "activity",
        "sessions",
        "town",
        "lens_view",
    ] {
        let code = format!("code of {name}");
        std::fs::write(dir.path().join(format!("{name}.wasm")), code).unwrap();
    }
    std::fs::write(dir.path().join("town.params"), b"p").unwrap();
    dir
}

fn founding(dir: &tempfile::TempDir) -> Founding {
    Founding::read(&dir.path().join("founding.toml")).unwrap().0
}

fn ids(founding: &Founding) -> Vec<&str> {
    founding.programs.iter().map(|p| p.id.as_str()).collect()
}

#[test]
fn the_founding_file_alone_is_what_picking_its_programs_founds() {
    let dir = folder(CATALOG);
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    let named = ["chat".to_owned(), "activity".to_owned()];
    catalog.pick(&mut picked, &named).unwrap();
    assert_eq!(ids(&picked), ["programs", "chat", "activity"]);
    assert_eq!(picked.hooks, ["activity"]);
}

#[test]
fn a_pick_brings_what_it_needs_and_a_program_no_network_runs_without_stays() {
    let dir = folder(CATALOG);
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    catalog.pick(&mut picked, &["o/town".to_owned()]).unwrap();
    assert_eq!(ids(&picked), ["programs", "chat", "o/sessions", "o/town"]);
    assert!(picked.hooks.is_empty());
    let town = picked.programs.iter().find(|p| p.id == "o/town").unwrap();
    assert_eq!(
        town.params.as_deref(),
        Some(std::path::Path::new("town.params"))
    );
    assert_eq!(
        picked
            .programs
            .iter()
            .find(|p| p.id == "o/sessions")
            .unwrap()
            .roles,
        ["sessions"]
    );
}

#[test]
fn programs_that_need_each_other_come_together_in_catalog_order() {
    let cycled = CATALOG.replace(
        "title = \"Sessions\"\nsummary = \"s\"\n",
        "title = \"Sessions\"\nsummary = \"s\"\nneeds = [\"o/town\"]\n",
    );
    let dir = folder(&cycled);
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    catalog
        .pick(&mut picked, &["o/sessions".to_owned()])
        .unwrap();
    assert_eq!(ids(&picked), ["programs", "chat", "o/sessions", "o/town"]);
    let offered = super::offered_in(dir.path()).unwrap();
    let sessions = offered
        .iter()
        .find(|offer| offer.id == "o/sessions")
        .unwrap();
    assert_eq!(sessions.needs, ["chat", "o/town"]);
    assert_eq!(sessions.needed_by, ["o/town"]);
}

#[test]
fn a_pick_the_catalog_does_not_offer_is_refused() {
    let dir = folder(CATALOG);
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    let refused = catalog
        .pick(&mut picked, &["o/board".to_owned()])
        .unwrap_err();
    assert!(
        refused.to_string().contains("offers no program o/board"),
        "{refused}"
    );
}

#[test]
fn a_need_the_catalog_does_not_offer_is_refused_as_it_is_read() {
    let unoffered = CATALOG.replace("\"o/sessions\", \"chat\"", "\"o/board\"");
    let dir = folder(&unoffered);
    let refused = Catalog::read(dir.path()).unwrap_err();
    assert!(refused.to_string().contains("needs o/board"), "{refused}");
}

#[test]
fn each_offer_names_every_program_it_needs_and_every_one_needing_it() {
    let dir = folder(CATALOG);
    let offered = super::offered_in(dir.path()).unwrap();
    let of = |id: &str| offered.iter().find(|o| o.id == id).unwrap();
    assert!(of("programs").required && of("programs").founded);
    assert!(!of("chat").required && of("chat").founded);
    assert!(!of("o/town").founded);
    assert_eq!(of("o/town").needs, ["chat", "o/sessions"]);
    assert_eq!(of("chat").needed_by, ["o/town"]);
    assert_eq!(of("o/town").params, b"p");
    let framed = blob::frame(host::CODE_KIND, b"code of town").unwrap();
    let entry = blob::contract::Entry::of(&framed).unwrap();
    assert_eq!(
        (of("o/town").code, of("o/town").code_len),
        (entry.id, entry.len)
    );
}

#[test]
fn a_put_is_staged_from_the_catalog_code_it_names_and_refused_for_any_other() {
    let dir = folder(CATALOG);
    let shelf = super::Shelf::read(dir.path()).unwrap();
    let framed = blob::frame(host::CODE_KIND, b"code of chat").unwrap();
    let entry = blob::contract::Entry::of(&framed).unwrap();
    assert_eq!(shelf.framed_for(&[entry]).unwrap(), framed);
    let other = blob::frame(host::CODE_KIND, b"other").unwrap();
    let other = blob::contract::Entry::of(&other).unwrap();
    assert_eq!(
        shelf.framed_for(&[other]).unwrap_err().reason,
        abi::reason::NOT_FOUND
    );
}

#[test]
fn the_pack_lists_every_blob_it_holds_under_the_kind_it_names_and_stages_it_as_that_kind() {
    let named = "[[blobs]]\nname = \"pictures\"\nkind = \"picture\"\nfile = \"pictures.tar\"\n";
    let dir = folder(&format!("{CATALOG}{named}"));
    std::fs::write(dir.path().join("pictures.tar"), b"pictures").unwrap();
    std::fs::write(dir.path().join("compute.halo.wasm"), b"guest").unwrap();
    let shelf = super::Shelf::read(dir.path()).unwrap();
    let ask = |after: Option<String>, limit| crate::wire::CatalogAsk { after, limit };
    let first = shelf.pack(&ask(None, 6)).unwrap();
    assert_eq!(first.next.as_deref(), Some("lens"));
    let rest = shelf.pack(&ask(first.next, 100)).unwrap();
    let packed: Vec<_> = (rest.packed.iter())
        .map(|held| held.read().unwrap())
        .collect();
    let listed: Vec<(&str, &str)> = (packed.iter())
        .map(|held| (held.name.as_str(), held.kind.as_str()))
        .collect();
    let pictures = ("pictures", "picture");
    assert_eq!(listed, [("compute.halo.wasm", host::CODE_KIND), pictures]);
    assert_eq!(rest.next, None);
    let framed = blob::frame("picture", b"pictures").unwrap();
    let entry = blob::contract::Entry::of(&framed).unwrap();
    assert_eq!(packed[1].blob, entry.id);
    assert_eq!(
        shelf.framed_for(std::slice::from_ref(&entry)).unwrap(),
        framed
    );
    let as_code = blob::contract::Entry {
        kind: host::CODE_KIND.to_owned(),
        ..entry
    };
    assert_eq!(
        shelf.framed_for(&[as_code]).unwrap_err().reason,
        abi::reason::NOT_FOUND
    );
}

#[test]
fn the_catalog_answers_a_page_at_a_time_in_its_own_order() {
    let dir = folder(CATALOG);
    let shelf = super::Shelf::read(dir.path()).unwrap();
    let all = super::offered_in(dir.path()).unwrap();
    let ask = |after: Option<String>, limit| crate::wire::CatalogAsk { after, limit };
    let first = shelf.page(&ask(None, 2)).unwrap();
    assert_eq!(first.offered, all[..2]);
    assert_eq!(first.next.as_deref(), Some(all[1].id.as_str()));
    let rest = shelf.page(&ask(first.next, 100)).unwrap();
    assert_eq!(rest.offered, all[2..]);
    assert_eq!(rest.next, None);
    let unlisted = shelf.page(&ask(Some("gone".to_owned()), 100));
    assert_eq!(unlisted.unwrap_err().reason, abi::reason::STALE);
}

#[test]
fn a_folder_with_no_catalog_founds_its_founding_file_whole_and_offers_nothing() {
    let dir = folder(CATALOG);
    std::fs::remove_file(dir.path().join("catalog.toml")).unwrap();
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    catalog.pick(&mut picked, &[]).unwrap();
    assert_eq!(ids(&picked), ["programs", "chat", "activity"]);
    assert!(super::offered_in(dir.path()).unwrap().is_empty());
}

#[test]
fn a_picked_view_is_founded_as_a_view() {
    let dir = folder(CATALOG);
    let catalog = Catalog::read(dir.path()).unwrap();
    let mut picked = founding(&dir);
    catalog.pick(&mut picked, &["lens".to_owned()]).unwrap();
    assert_eq!(ids(&picked), ["programs"]);
    let views: Vec<&str> = picked.blobs.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(views, ["lens"]);
    let offered = super::offered_in(dir.path()).unwrap();
    let lens = offered.iter().find(|o| o.id == "lens").unwrap();
    assert!(lens.view && !lens.founded);
}
