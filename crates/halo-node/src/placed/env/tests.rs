// An env: its folder under the placement's (or the placement's own when unconfined), its logs, the
// paths opened to it, and each confinement of its commands, keepers and file child built from it.
use std::collections::BTreeMap;

use abi::carrier::{self, valset};
use abi::kernel::validators::QueryPolicy;
use abi::role::halo::{Capability, Opened};
use axum::http::StatusCode;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;
use crate::attached::lent::Lender;
use crate::attached::way::told;
use crate::placed::blobs::{Blobs, no_room};
use crate::placed::opening::Place;

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn env(opened: Vec<Opened>, isolation: Isolation) -> Env {
    Env {
        scope: Scope {
            folder: "21".into(),
            opened,
        },
        isolation,
    }
}

fn opened(path: &Path, writable: bool) -> Opened {
    Opened {
        path: path.display().to_string(),
        writable,
    }
}

fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

fn located_folder(dir: &Path, logs: &Path, opened: Vec<Opened>) -> Located {
    located(dir, logs, &env(opened, Isolation::Folder), &Opening::Whole).unwrap()
}

fn lender(key: &PrivateKey) -> std::sync::Arc<Lender> {
    std::sync::Arc::new(Lender::new(key.clone(), "/halo".into()))
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn the_folder_is_written_and_its_logs_read_and_both_are_made() {
    let (dir, logs) = (folder(), folder());
    let located = located_folder(dir.path(), logs.path(), Vec::new());
    let made = real(&dir.path().join("21"));
    let logged = real(&logs.path().join(LOGS).join("21"));
    assert_eq!(located.folder, made);
    assert_eq!(located.kept_as(), Some(made.as_path()));
    assert_eq!(located.logs, logged);
    assert!(located.rules.write.contains(&made));
    assert!(located.rules.read.contains(&logged));
    assert!(!located.rules.write.contains(&logged));
    assert_eq!(located.rules.net, Net::Host);
}

#[test]
fn a_confined_folder_that_is_not_a_plain_path_inside_the_placements_is_refused() {
    let (dir, logs) = (folder(), folder());
    let isolations = [Isolation::Folder, Isolation::Full { connect: vec![443] }];
    for isolation in isolations {
        for asked in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "./a",
            "secrets",
            "secrets/a",
            "images",
            "kept/7",
        ] {
            let asked_env = Env {
                scope: Scope {
                    folder: asked.into(),
                    opened: Vec::new(),
                },
                isolation: isolation.clone(),
            };
            let refused =
                located(dir.path(), logs.path(), &asked_env, &Opening::Whole).unwrap_err();
            assert_eq!(refused.reason, reason::INVALID_INPUT, "{asked:?}");
        }
    }
}

#[test]
fn an_unconfined_env_naming_no_folder_runs_in_the_placements_own_and_is_kept_as_none() {
    let (dir, logs) = (folder(), folder());
    let own = Env {
        scope: Scope {
            folder: String::new(),
            opened: Vec::new(),
        },
        isolation: Isolation::Unconfined,
    };
    let located = located(dir.path(), logs.path(), &own, &Opening::Whole).unwrap();
    assert_eq!(located.folder, real(dir.path()));
    assert_eq!(located.kept_as(), None);
    let made = Made {
        located,
        how: How::Unconfined(Told {
            way: Way::NOWHERE,
            network: None,
        }),
    };
    let image = Path::new("/opt/halo/bin/halo");
    let given = Given::default();
    let keeper = (made.keeper(image, dir.path(), &given, &argv(&["true"]))).unwrap();
    let at = real(dir.path());
    assert_eq!(keeper.keeper.get_current_dir(), Some(at.as_path()));
    assert_eq!(keeper.within, None);
}

#[test]
fn an_opened_path_is_read_or_written_as_it_was_opened() {
    let (dir, logs, shown, shared) = (folder(), folder(), folder(), folder());
    let opened = vec![opened(shown.path(), false), opened(shared.path(), true)];
    let located = located_folder(dir.path(), logs.path(), opened);
    assert!(located.rules.read.contains(&shown.path().to_path_buf()));
    assert!(!located.rules.write.contains(&shown.path().to_path_buf()));
    assert!(located.rules.write.contains(&shared.path().to_path_buf()));
}

#[test]
fn a_path_reached_through_a_symlink_keeps_the_name_it_was_given_so_a_full_env_binds_it_there() {
    let (dir, logs, held) = (folder(), folder(), folder());
    let target = held.path().join("usr-lib");
    fs::create_dir(&target).unwrap();
    let link = held.path().join("lib64");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let located = located_folder(dir.path(), logs.path(), vec![opened(&link, false)]);
    assert!(located.rules.read.contains(&link));
    assert!(!located.rules.read.contains(&real(&target)));
    let system = sandbox::system();
    assert!(
        system
            .read
            .iter()
            .all(|named| located.rules.read.contains(named))
    );
}

#[test]
fn an_opened_path_that_is_not_there_opens_nothing_and_a_relative_one_is_refused() {
    let (dir, logs) = (folder(), folder());
    let gone = dir.path().join("gone");
    let located = located_folder(dir.path(), logs.path(), vec![opened(&gone, true)]);
    let held = located.rules.read.iter().chain(&located.rules.write);
    assert!(held.into_iter().all(|path| !path.ends_with("gone")));
    let relative = Opened {
        path: "home/a".into(),
        writable: false,
    };
    let asked = env(vec![relative], Isolation::Folder);
    let refused = super::located(dir.path(), logs.path(), &asked, &Opening::Whole).unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}

#[test]
fn the_file_child_runs_under_the_folders_rules_with_its_program_read_and_no_network() {
    let (dir, logs) = (folder(), folder());
    let located = located_folder(dir.path(), logs.path(), Vec::new());
    let image = Image {
        program: "/opt/halo/images/halo".into(),
        read: "/opt/halo/images".into(),
    };
    let rules = answerer(&located.rules, &image);
    assert_eq!(rules.write, located.rules.write);
    assert!(rules.read.contains(&image.read));
    assert_eq!(rules.net, Net::default());
}

#[test]
fn a_shell_runs_in_its_folder_with_only_the_kept_env_or_is_refused_where_nothing_confines() {
    let folder = Path::new("/placement/21");
    let made = std::process::Command::new("/bin/sh");
    let command = commanded(Ok(made), folder, &["-c", "true"]).unwrap();
    assert_eq!(command.get_current_dir(), Some(folder));
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [OsStr::new("-c"), OsStr::new("true")]);
    let env: BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env.get(&OsStr::new("HOME")),
        Some(&Some(folder.as_os_str()))
    );
    assert_eq!(
        env.get(&OsStr::new("TMPDIR")),
        Some(&Some(folder.as_os_str()))
    );
    let kept = ["HOME", "TMPDIR", "PATH", "LANG"].map(OsStr::new);
    assert!(env.keys().all(|name| kept.contains(name)), "{env:?}");
    let refused = commanded::<&str>(Err("no confinement".into()), folder, &[]).unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
}

#[test]
fn a_computer_that_cannot_confine_fully_refuses_a_full_env_saying_why_and_never_confines_less() {
    let why = "bwrap gives a run no /proc of its own";
    let runs_none = Readiness {
        runs: Err(why.into()),
        shells: Ok(()),
    };
    let runs_alone = Readiness {
        runs: Ok(Ready::default()),
        shells: Err(why.into()),
    };
    for ready in [runs_none, runs_alone] {
        let refused = wrapper(&ready, None, None).unwrap_err();
        assert_eq!(refused.reason, reason::WRONG_STATE);
        assert!(refused.sentence.contains(why), "{refused}");
    }
}

#[test]
fn a_full_env_on_linux_needs_bwrap_and_the_runs_cgroup_and_on_a_mac_seatbelt_alone() {
    let ready = |keepers: Option<PathBuf>| Readiness {
        runs: Ok(Ready {
            keepers,
            ..Ready::default()
        }),
        shells: Ok(()),
    };
    let bwrap = Some(PathBuf::from("/usr/bin/bwrap"));
    let runs = Some(PathBuf::from("/sys/fs/cgroup/halo/keepers"));
    match System::THIS {
        System::Linux => {
            assert!(wrapper(&ready(None), bwrap.clone(), None).is_err());
            assert!(wrapper(&ready(runs.clone()), None, None).is_err());
            let made = wrapper(&ready(runs), bwrap, None).unwrap();
            assert!(matches!(made, Wrapper::Bubblewrap { .. }));
        }
        System::Mac | System::Other => {
            let made = wrapper(&ready(None), None, None).unwrap();
            assert!(matches!(made, Wrapper::Seatbelt));
        }
    }
}

#[test]
fn a_full_env_writes_its_folder_and_reaches_the_ports_it_was_given_alone() {
    let (dir, logs) = (folder(), folder());
    let located = located_folder(dir.path(), logs.path(), Vec::new());
    let rules = full_rules(&located.rules, vec![443], false);
    assert!(rules.write.contains(&located.folder));
    let reached = Net::Ports {
        connect: vec![443],
        peers: Vec::new(),
        listen: false,
    };
    assert_eq!(rules.net, reached);
}

#[test]
fn a_full_env_is_told_its_node_whatever_its_ports_and_connects_to_it_beside_them() {
    let key = PrivateKey::from_seed(1);
    let told = |bound: &str, path, members: &[&str], ports: &[u16], closed| {
        let own = OwnApi::new(bound.parse().unwrap(), lender(&key), move || Some(path));
        let network = told::network(members, closed);
        let mut connect = ports.to_vec();
        let way = way_opened(&own, &network, &mut connect);
        (way.url(&Lent::told("/command/ab")), connect)
    };
    let named = ["wss://pond.example:443"];
    let here = "127.0.0.1:9180";
    let (direct, relayed) = (halo::Path::Direct, halo::Path::Relayed);
    let own = (Some("http://127.0.0.1:9180".to_owned()), vec![22, 9180]);
    let public = Some("https://pond.example:443".to_owned());
    for (path, members) in [(direct, &[][..]), (relayed, &[]), (direct, &named)] {
        assert_eq!(
            told(here, path, members, &[22], false),
            own,
            "{path:?} {members:?}"
        );
    }
    let beside = (public.clone(), vec![22, 443]);
    assert_eq!(told(here, relayed, &named, &[22], false), beside);
    assert_eq!(
        told(here, relayed, &named, &[443], false),
        (public, vec![443])
    );
    let elsewhere = "192.168.75.48:9180";
    assert_eq!(told(elsewhere, direct, &[], &[22], false), (None, vec![22]));
    for path in [direct, relayed] {
        let (url, connect) = told(here, path, &named, &[22], true);
        assert_eq!(url.unwrap(), "http://127.0.0.1:9180/command/ab");
        assert_eq!(connect, [22, 9180]);
    }
}

#[test]
fn a_full_env_has_a_home_of_its_own_and_reads_none_of_the_computers_git_settings() {
    let env = kept_env(Path::new("/placement/21"));
    let said = |name: &str, value: &str| env.contains(&(name.to_owned(), value.into()));
    assert!(said("HOME", "/placement/21"), "{env:?}");
    assert!(said("GIT_CONFIG_NOSYSTEM", "1"), "{env:?}");
}

#[test]
fn a_fully_confined_commands_keeper_starts_it_under_confine_with_no_reach_of_its_own() {
    let (dir, logs, kept) = (folder(), folder(), folder());
    let located = located_folder(dir.path(), logs.path(), Vec::new());
    let full = Full {
        rules: full_rules(&located.rules, vec![443], false),
        env: kept_env(&located.folder),
        told: Told {
            way: told::lent("127.0.0.1:9180"),
            network: Some("pond-0a1b2c3d".into()),
        },
        leads: Leads::AsItsComputer { loopback: None },
        wrapper: Wrapper::Seatbelt,
    };
    let made = Made {
        located,
        how: How::Full(Box::new(full)),
    };
    let image = Path::new("/opt/halo/bin/halo");
    let asked = argv(&["sh", "-c", "true"]);
    let lent = Lent::told("/command/ab");
    let given = Given {
        lent: Some(&lent),
        ..Given::default()
    };
    let keeper = made.keeper(image, kept.path(), &given, &asked).unwrap();
    assert_eq!(keeper.within, None);
    let said: Vec<&OsStr> = keeper.argv.iter().map(OsString::as_os_str).collect();
    assert_eq!(said[0], image.as_os_str());
    assert_eq!(said[1], OsStr::new(CONFINE));
    let connects = [OsStr::new("--connect"), OsStr::new("443")];
    assert!(said.windows(2).any(|pair| pair == connects));
    let ends = said
        .iter()
        .position(|arg| *arg == OsStr::new("--"))
        .unwrap();
    let command = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new("true")];
    assert_eq!(&said[ends + 1..], command);
    let env = wrap::env_read(&kept.path().join(ENV_FILE)).unwrap();
    let node = (
        backend::NODE.into(),
        "http://127.0.0.1:9180/command/ab".into(),
    );
    let network = (backend::NETWORK.into(), "pond-0a1b2c3d".into());
    assert!(env.contains(&node) && env.contains(&network), "{env:?}");
}

#[test]
fn an_approved_command_is_confined_to_what_its_approval_names_and_asks_its_program_alone() {
    let (dir, kept) = (folder(), folder());
    let approved = Approved {
        file: "/apps/bin/agy".into(),
        words: argv(&["acp", "--disable-telemetry"]),
        parts: Some("/apps/agy".into()),
        sha256: None,
        folder: "/home/eddy/neon".into(),
        connect: vec![53, 443],
        by: 18,
    };
    let found = Found {
        file: "/apps/1.6.4/agy".into(),
        parts: Some("/apps/agy".into()),
        sha256: [0; 32],
    };
    let home = PathBuf::from("/home/eddy/neon");
    let placement = real(dir.path());
    let made = of_an_approval(
        placement,
        &approved,
        None,
        &found,
        home.clone(),
        Vec::new(),
        Wrapper::Seatbelt,
    );
    assert_eq!(made.kept_as(), None);
    let image = Path::new("/opt/halo/bin/halo");
    let asked = found.argv(&approved).unwrap();
    let asking = Asking::made(dir.path(), kept.path()).unwrap();
    let given = Given {
        asking: Some(&asking),
        lent: None,
    };
    let keeper = (made.keeper(image, kept.path(), &given, &asked)).unwrap();
    let said: Vec<&str> = (keeper.argv.iter())
        .map(|arg| arg.to_str().unwrap())
        .collect();
    let of = |flag: &str| {
        let pairs = said.windows(2).filter(|pair| pair[0] == flag);
        pairs.map(|pair| pair[1]).collect::<Vec<_>>()
    };
    let system = sandbox::system();
    let added = |all: Vec<&str>, system: &[PathBuf]| {
        let all = all.into_iter().map(PathBuf::from);
        let devices = READ_DEVICES.map(PathBuf::from);
        all.filter(|path| !system.contains(path) && !devices.contains(path))
            .collect::<Vec<_>>()
    };
    let lent = asking.opened(Within::default());
    assert_eq!(
        added(of("--read"), &system.read),
        [&[found.file.clone(), "/apps/agy".into()][..], &lent.read].concat()
    );
    assert_eq!(
        added(of("--write"), &system.write),
        [&[home, sandbox::TERMINALS.into()][..], &lent.write].concat()
    );
    assert_eq!(of("--connect"), ["53", "443"]);
    assert_eq!(of("--mark"), [keep::mark(kept.path())]);
    assert!(said.contains(&"--listen"), "{said:?}");
    let command = ["--", "/apps/1.6.4/agy", "acp", "--disable-telemetry"];
    assert!(said.ends_with(&command), "{said:?}");
    let env = fs::read(kept.path().join(ENV_FILE)).unwrap();
    let env = String::from_utf8_lossy(&env);
    assert!(env.contains("/home/eddy/neon"), "{env}");
    assert!(env.contains("DUCKTAPE_WORKSPACE"), "{env}");
    for unsaid in [backend::NODE, backend::NETWORK] {
        assert!(!env.contains(unsaid), "{env}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_led_beyond_is_told_its_one_place_and_where_it_hears_of_a_further_address() {
    use std::os::unix::fs::FileTypeExt as _;
    let (dir, kept) = (folder(), folder());
    let approved = Approved {
        file: "/apps/agy".into(),
        words: Vec::new(),
        parts: None,
        sha256: None,
        folder: "/home/eddy/neon".into(),
        connect: vec![443],
        by: 18,
    };
    let found = Found {
        file: "/apps/agy".into(),
        parts: None,
        sha256: [0; 32],
    };
    let place = "100.64.0.7:22".parse().unwrap();
    let made = of_an_approval(
        real(dir.path()),
        &approved,
        Some(place),
        &found,
        "/home/eddy/neon".into(),
        Vec::new(),
        Wrapper::Bubblewrap {
            bwrap: "/usr/bin/bwrap".into(),
            pasta: Some("/usr/bin/pasta".into()),
        },
    );
    let image = Path::new("/opt/halo/bin/halo");
    let asked = found.argv(&approved).unwrap();
    let keeper = (made.keeper(image, kept.path(), &Given::default(), &asked)).unwrap();
    let further = kept.path().join(beyond::FURTHER);
    let said: Vec<&str> = (keeper.argv.iter())
        .map(|arg| arg.to_str().unwrap())
        .collect();
    let of = |said: &[&str], flag: &str| {
        let pairs = said.windows(2).filter(|pair| pair[0] == flag);
        pairs
            .map(|pair| pair[1].to_owned())
            .collect::<Vec<String>>()
    };
    assert_eq!(of(&said, "--further"), [further.to_str().unwrap()]);
    assert!(fs::metadata(further).unwrap().file_type().is_fifo());
    let confined = said.iter().position(|arg| *arg == CONFINE).unwrap();
    let (led, confined) = said.split_at(confined);
    assert_eq!(of(led, "--connect"), ["443"]);
    assert_eq!(of(led, "--place"), ["100.64.0.7:22"]);
    assert_eq!(of(confined, "--connect"), ["443", "22"]);
}

#[test]
fn a_command_that_may_reach_one_place_starts_only_where_addresses_are_told_apart() {
    let place = "100.64.0.7:22".parse().unwrap();
    let linux = Wrapper::Bubblewrap {
        bwrap: "/usr/bin/bwrap".into(),
        pasta: Some("/usr/bin/pasta".into()),
    };
    assert_eq!(led_to(place, &linux), Ok(()));
    let refused = led_to(place, &Wrapper::Seatbelt).unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
    assert!(refused.sentence.contains("100.64.0.7:22"), "{refused}");
}

#[tokio::test]
async fn a_command_is_told_its_network_and_lent_its_computers_reads_unless_that_answers_others_too()
{
    let key = PrivateKey::from_seed(1);
    let own_api = OwnApi::new("127.0.0.1:9180".parse().unwrap(), lender(&key), || None);
    let own = told::own("127.0.0.1:9180");
    let lent = own_api.way(&told::network(&[], true), &[]);
    assert_ne!(own, lent);
    let says = |policy| {
        let answer = carrier::Answer::Valset(valset::Answer::QueryPolicy(policy));
        abi::encode(&abi::encode(&answer))
    };
    let refuses = |reason, why| abi::encode(&Refusal::new(reason, why));
    let traps = refuses(reason::WRONG_STATE, "it traps");
    let is_older = refuses(reason::UNSUPPORTED, "it reads no QueryPolicy");
    let answers = [
        (StatusCode::OK, says(QueryPolicy::Open), &own),
        (StatusCode::OK, says(QueryPolicy::Signed), &own),
        (StatusCode::OK, says(QueryPolicy::Closed), &lent),
        (StatusCode::BAD_REQUEST, is_older, &own),
        (StatusCode::BAD_REQUEST, traps, &lent),
    ];
    let ready = Readiness {
        runs: Err("no cgroup".into()),
        shells: Ok(()),
    };
    for (status, answer, way) in answers {
        let (client, _) = super::super::query::tests::node(status, answer);
        let talk = Talk {
            client,
            own_api: own_api.clone(),
            blobs: Blobs::kept_in(Path::new("unbegun"), no_room),
            key: key.clone(),
            placing: None,
            heads: tokio::sync::watch::channel(None).1,
        };
        for isolation in [Isolation::Unconfined, Isolation::Folder] {
            let (dir, logs) = (folder(), folder());
            let located = located_folder(dir.path(), logs.path(), Vec::new());
            let made = made(located, isolation, &ready, &talk).await.unwrap();
            let (How::Unconfined(told) | How::Folder(told)) = &made.how else {
                panic!("a command confined to a folder at most")
            };
            assert_eq!(&told.way, way);
            assert_eq!(told.network.as_deref(), Some("duckpond-00000000"));
        }
    }
}

#[test]
fn a_folder_confined_commands_keeper_confines_it_to_the_folders_reach() {
    let (dir, logs, kept) = (folder(), folder(), folder());
    let located = located_folder(dir.path(), logs.path(), Vec::new());
    let write = located.rules.write.clone();
    let made = Made {
        located,
        how: How::Folder(Told {
            way: told::lent("127.0.0.1:9180"),
            network: Some("pond-0a1b2c3d".into()),
        }),
    };
    let image = Path::new("/opt/halo/bin/halo");
    let lent = Lent::told("/command/ab");
    let given = Given {
        lent: Some(&lent),
        ..Given::default()
    };
    let keeper = (made.keeper(image, kept.path(), &given, &argv(&["true"]))).unwrap();
    let said = |name: &str| {
        let mut envs = keeper.keeper.get_envs();
        envs.find(|(named, _)| *named == name).unwrap().1
    };
    let node = OsStr::new("http://127.0.0.1:9180/command/ab");
    assert_eq!(said(backend::NODE), Some(node));
    assert_eq!(said(backend::NETWORK), Some(OsStr::new("pond-0a1b2c3d")));
    assert_eq!(keeper.within.unwrap().write, write);
    assert_eq!(keeper.argv, [OsString::from("true")]);
}

#[test]
fn a_program_let_run_only_confined_commands_runs_none_as_the_owner_and_each_in_a_folder_of_one_name()
 {
    let (dir, logs, given) = (folder(), folder(), folder());
    let confined = abi::role::halo::Given {
        powers: vec![Capability::Confined],
        folders: vec![opened(&real(given.path()), true)],
        ..Default::default()
    };
    let opening = Opening::of(&Place {
        given: &confined,
        written: &Default::default(),
        dir: dir.path(),
        home: dir.path(),
    })
    .unwrap();
    let asked = |folder: &str, opened: Vec<Opened>, isolation| {
        let scope = Scope {
            folder: folder.to_owned(),
            opened,
        };
        located(dir.path(), logs.path(), &Env { scope, isolation }, &opening)
    };
    for folder in ["", "21"] {
        let refused = asked(folder, Vec::new(), Isolation::Unconfined).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{folder:?}");
    }
    let nested = asked("21/deeper", Vec::new(), Isolation::Folder).unwrap_err();
    assert_eq!(nested.reason, reason::INVALID_INPUT);
    let owners = asked("21", vec![opened(logs.path(), false)], Isolation::Folder);
    assert_eq!(owners.unwrap_err().reason, reason::UNAUTHORIZED);
    let shown = vec![opened(given.path(), true)];
    let located = asked("21", shown, Isolation::Folder).unwrap();
    assert!(located.rules.write.contains(&real(given.path())));
}
