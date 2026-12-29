//! The small app a Mac's nodes and halos run under, `Ducktape node`, one for each account.
//!
//! macOS lets a program reach the devices beside its computer by who answers for it: the app that started it, as that app
//! was then, or, for one launchd starts, the program itself, each build of it another one. So a node an app started is cut
//! off, with nobody asked, once that app is exchanged, and one launchd keeps is asked about again at every core. This app
//! answers instead for whatever is kept running here: the process turns into it as it starts, and it runs the node as its
//! child. Its person is asked once, since it is made once and then stays as it is, whatever core runs under it. That is why
//! all it does is [`answers`]: every later core finds it as this one made it.
use std::ffi::{OsStr, OsString};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;

use crate::adopted::{self, Role};
use crate::{Workspace, lifetime, service, signal};

/// The word its program is started with, before the program it is to run and that one's arguments. The apps already made
/// know this one.
pub const ANSWERS: &str = "answer-for";

/// Names the app's process to the node it starts, which keeps it for each core that takes its place.
const ANSWERED_BY: &str = "DUCKTAPE_ANSWERED_BY";

const NAME: &str = "Ducktape node";

/// All the app does: it runs the program it is told as its child, with everything it was left and handed itself, hands it
/// each stop, and ends as it ends.
pub fn answers() -> ExitCode {
    match answered(std::env::args_os().skip(2)) {
        Ok(code) => ExitCode::from(code),
        Err(why) => {
            eprintln!("{NAME}: {why}");
            ExitCode::FAILURE
        }
    }
}

fn answered(mut command: impl Iterator<Item = OsString>) -> Result<u8, String> {
    use std::os::unix::process::ExitStatusExt as _;
    let program = command
        .next()
        .ok_or("it was told no program to run".to_owned())?;
    let said = |error: std::io::Error| format!("{}: {error}", program.display());
    let _stops = signal::HandedOn::from_now().map_err(said)?;
    let mut child = Command::new(&program).args(command).spawn().map_err(said)?;
    service::lets_go_of_what_it_was_handed().map_err(said)?;
    signal::keeps(Some(child.id()));
    lifetime::ended(&child).map_err(|errno| said(errno.into()))?;
    signal::keeps(None);
    let status = child.wait().map_err(said)?;
    let code = status.code().or(status.signal().map(|signal| 128 + signal));
    Ok(code.and_then(|code| u8::try_from(code).ok()).unwrap_or(1))
}

pub(crate) fn answered_for(workspace: &Workspace, role: Role) -> Result<(), String> {
    turned::where_it_is_kept(workspace, role)
}

pub(crate) fn is_answered_for() -> Result<bool, String> {
    let own = std::process::id();
    let Some(app) = app_of(std::env::var_os(ANSWERED_BY).as_deref(), own) else {
        return Ok(false);
    };
    if service::parent() != Some(app) {
        return Err(format!("\"{NAME}\", which was to answer for this, is gone"));
    }
    for (name, value) in taken_over(app, own, |name| std::env::var_os(name)) {
        // SAFETY: this process runs one thread
        unsafe { std::env::set_var(name, value) };
    }
    ends_with(app);
    Ok(true)
}

/// The app that answers for the process `own`: one that just started it, or that started the core it was before.
fn app_of(named: Option<&OsStr>, own: u32) -> Option<u32> {
    let named = named?;
    let kept = adopted::left_to(own, named);
    kept.as_deref().unwrap_or(named).to_str()?.parse().ok()
}

/// What the child `own` of `app` says in its env, for itself and each core that takes its place: all that was left to the
/// app's process is left to it, and the app is its keeper, with whoever kept that process above it.
fn taken_over(
    app: u32,
    own: u32,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    let mut taken = adopted::taken_over(app, own, &env);
    taken.extend(service::taken_over(app, own, &env));
    taken.push((ANSWERED_BY, adopted::leaving(own, app.to_string())));
    taken
}

/// Ends this process at once when the app is gone, as whoever ended the app meant for what runs under it, and before
/// whoever keeps it starts another node beside this one.
fn ends_with(app: u32) {
    std::thread::spawn(move || match service::exited(app) {
        // SAFETY: kill reads no memory of this process
        Ok(()) => _ = unsafe { libc::raise(libc::SIGKILL) },
        Err(why) => tracing::warn!(
            target: "ducktape::node",
            event = "app_unwatched",
            why,
            "this goes on should the app it runs under end"
        ),
    });
}

/// Why no app answers for this process where one was to, for its log, which starts later.
pub(crate) static UNANSWERED: OnceLock<String> = OnceLock::new();

#[cfg(not(target_os = "macos"))]
mod turned {
    use super::{Role, Workspace};

    pub fn where_it_is_kept(_: &Workspace, _: Role) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod turned {
    use std::convert::Infallible;
    use std::ffi::{CStr, CString, OsString, c_char, c_int, c_void};
    use std::fs::File;
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    use super::{ANSWERED_BY, ANSWERS, NAME, Role, UNANSWERED, Workspace};
    use crate::service::{self, ran};
    use crate::{adopted, whole};

    const FOLDER: &str = "Library/Application Support/industries.ducktape.node";
    const PROGRAM: &str = "Contents/MacOS/ducktape";
    const ICON: &str = "Contents/Resources/node.icns";

    pub fn where_it_is_kept(workspace: &Workspace, role: Role) -> Result<(), String> {
        service::takes_launchds_socket()?;
        let has_a_terminal = File::open("/dev/tty").is_ok();
        let is_kept = service::is_handed() && !has_a_terminal;
        if !is_kept {
            return Ok(());
        }
        let unanswered = match made() {
            Ok(app) => adopted::through_another(workspace, role, || {
                let Err(why) = turned_into(&app);
                why
            })?,
            Err(why) => Some(why),
        };
        if let Some(why) = unanswered {
            UNANSWERED.get_or_init(|| why);
        }
        Ok(())
    }

    /// The program of this account's app, which the first to ask for it makes while the others wait.
    fn made() -> Result<PathBuf, String> {
        let folder = service::home()?.join(FOLDER);
        let on = |error: std::io::Error| format!("{}: {error}", folder.display());
        std::fs::create_dir_all(&folder).map_err(on)?;
        let turn = File::create(folder.join("turn")).map_err(on)?;
        turn.lock().map_err(on)?;
        let app = folder.join(format!("{NAME}.app"));
        if !app.exists() {
            let part = folder.join("part");
            let _ = std::fs::remove_dir_all(&part);
            let made = part.join(format!("{NAME}.app"));
            makes(&made)?;
            whole::place(&made, &app).map_err(|error| error.to_string())?;
            let _ = std::fs::remove_dir(&part);
        }
        known(&app)?;
        let program = app.join(PROGRAM);
        ran(&program.display().to_string(), &[ANSWERS, "/usr/bin/true"])?;
        Ok(program)
    }

    /// Deletes the app once this account has no node and no halo left to run under it.
    pub fn goes_with_the_last() -> Result<(), String> {
        let has_nodes = !crate::nodes::here(&ducktape_home::root()?).is_empty();
        let folder = service::home()?.join(FOLDER);
        let stays = has_nodes || service::keeps_any()? || !folder.exists();
        match stays {
            true => Ok(()),
            false => std::fs::remove_dir_all(&folder)
                .map_err(|error| format!("{}: {error}", folder.display())),
        }
    }

    /// Makes the app at `app` out of this program, signed by nobody: macOS then knows it by its names, the account's own,
    /// and its bytes, which stay as they are.
    fn makes(app: &Path) -> Result<(), String> {
        let on = |error: std::io::Error| format!("{}: {error}", app.display());
        for folder in ["Contents/MacOS", "Contents/Resources"] {
            std::fs::create_dir_all(app.join(folder)).map_err(on)?;
        }
        let languages = ran("defaults", &["read", "-g", "AppleLanguages"]);
        let account = rustix::process::getuid().as_raw();
        let defined = super::plist(account, &languages.unwrap_or_default());
        std::fs::write(app.join("Contents/Info.plist"), defined).map_err(on)?;
        std::fs::write(app.join(ICON), include_bytes!("../assets/node.icns")).map_err(on)?;
        copied(account, &app.join(PROGRAM)).map_err(on)?;
        ran(
            "/usr/bin/codesign",
            &["--force", "--sign", "-", &app.display().to_string()],
        )
        .map(drop)
    }

    /// Writes this program at `to` as `account`'s app, and none of what the system keeps about the file it is in.
    fn copied(account: u32, to: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut program = std::fs::read(std::env::current_exe()?)?;
        super::known_apart(&mut program, account)
            .ok_or_else(|| std::io::Error::other("this program has no UUID"))?;
        let mut options = File::options();
        let mut copy = options.write(true).create(true).mode(0o755).open(to)?;
        copy.write_all(&program)
    }

    /// Tells macOS of the app, whose name and words it then asks with.
    fn known(app: &Path) -> Result<(), String> {
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFURLCreateFromFileSystemRepresentation(
                allocator: *const c_void,
                path: *const u8,
                len: isize,
                is_a_folder: u8,
            ) -> *const c_void;
            fn CFRelease(held: *const c_void);
        }
        #[link(name = "CoreServices", kind = "framework")]
        unsafe extern "C" {
            fn LSRegisterURL(url: *const c_void, again: u8) -> i32;
        }
        let path = app.as_os_str().as_bytes();
        // SAFETY: the path is read at its own length, and the url made of it is given back once told
        let status = unsafe {
            let len = path.len() as isize;
            let url =
                CFURLCreateFromFileSystemRepresentation(std::ptr::null(), path.as_ptr(), len, 1);
            if url.is_null() {
                return Err(format!("{}: macOS reads no such path", app.display()));
            }
            let status = LSRegisterURL(url, 1);
            CFRelease(url);
            status
        };
        match status {
            0 => Ok(()),
            _ => Err(format!(
                "macOS does not take {} for an app: {status}",
                app.display()
            )),
        }
    }

    /// Has the app take this process's place, with its pid and what it was handed, and answer for itself, not whoever
    /// started this process.
    fn turned_into(app: &Path) -> Result<Infallible, String> {
        const DISCLAIMS: &CStr = c"responsibility_spawnattrs_setdisclaim";
        type Disclaims = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, c_int) -> c_int;
        let own = std::env::current_exe().map_err(|error| error.to_string())?;
        if !own.exists() {
            return Err(format!("{} is gone from the disk", own.display()));
        }
        let start = [app.as_os_str().to_owned(), ANSWERS.into(), own.into()];
        let words: Result<Vec<CString>, _> = start
            .into_iter()
            .chain(std::env::args_os().skip(1))
            .map(|word: OsString| CString::new(word.as_bytes()))
            .collect();
        let words = words.map_err(|error| error.to_string())?;
        let mut arguments: Vec<*mut c_char> =
            words.iter().map(|word| word.as_ptr().cast_mut()).collect();
        arguments.push(std::ptr::null_mut());
        // SAFETY: the name is a string, and what is found under it is only called as what macOS has it be
        let disclaims = unsafe {
            let found = libc::dlsym(libc::RTLD_DEFAULT, DISCLAIMS.as_ptr());
            if found.is_null() {
                return Err("this macOS lets no program answer for itself".to_owned());
            }
            std::mem::transmute::<*mut c_void, Disclaims>(found)
        };
        // SAFETY: what other thread this process may run here, which waits for a stop, reads the env by std alone
        unsafe { std::env::set_var(ANSWERED_BY, std::process::id().to_string()) };
        let mut how: libc::posix_spawnattr_t = std::ptr::null_mut();
        // SAFETY: the attributes are made before they are read, and the arguments and the env end in null; where posix_spawn
        // comes back, it did nothing
        let code = unsafe {
            let made = libc::posix_spawnattr_init(&mut how);
            let set = libc::posix_spawnattr_setflags(&mut how, libc::POSIX_SPAWN_SETEXEC as _);
            match [made, set, disclaims(&mut how, 1)] {
                [0, 0, 0] => libc::posix_spawn(
                    std::ptr::null_mut(),
                    arguments[0],
                    std::ptr::null(),
                    &how,
                    arguments.as_ptr(),
                    *libc::_NSGetEnviron(),
                ),
                refused => refused.into_iter().find(|code| *code != 0).unwrap_or(0),
            }
        };
        // SAFETY: as above
        unsafe { std::env::remove_var(ANSWERED_BY) };
        let error = std::io::Error::from_raw_os_error(code);
        Err(format!("{}: {error}", app.display()))
    }
}

#[cfg(target_os = "macos")]
pub(crate) use turned::goes_with_the_last;

#[cfg(any(target_os = "macos", test))]
const ASKED: [&str; 2] = [
    "Your networks run on this Mac. This lets your other devices at home reach them directly.",
    "이 맥에서 네트워크가 돌고 있습니다. 허용하면 집 안의 다른 기기가 바로 연결됩니다.",
];

/// Gives `program`, as a Mac runs it, the UUID of `account`'s app in place of the one its build gave it. macOS finds whose
/// answer holds for a process by this UUID, so two apps that one release made for two accounts would share the first one's
/// answer, with nobody asked for the second.
#[cfg(any(target_os = "macos", test))]
fn known_apart(program: &mut [u8], account: u32) -> Option<()> {
    const MACH_O_64: u32 = 0xfeed_facf;
    const HEADER: usize = 32;
    const LC_UUID: u32 = 0x1b;
    const APP: u128 = 0x9d3a_61c8_2f0b_8e47_a5d2_7c16_0000_0000;
    let number = |program: &[u8], at: usize| {
        let bytes = program.get(at..)?.first_chunk()?;
        Some(u32::from_le_bytes(*bytes))
    };
    if number(program, 0)? != MACH_O_64 {
        return None;
    }
    let mut command = HEADER;
    for _ in 0..number(program, 16)? {
        if number(program, command)? == LC_UUID {
            let uuid = program.get_mut(command + 8..command + 24)?;
            uuid.copy_from_slice(&(APP | u128::from(account)).to_be_bytes());
            return Some(());
        }
        command += usize::try_from(number(program, command + 4)?).ok()?;
    }
    None
}

/// What the app says of itself: a name of its own for each account, since macOS takes what two places have under one name
/// for one app, and the words its question is asked with, in the first of the account's `languages` if this knows it.
/// macOS asks with these alone, whatever words an app has for other languages.
#[cfg(any(target_os = "macos", test))]
fn plist(account: u32, languages: &str) -> String {
    let [english, korean] = ASKED;
    let first = languages.split(|letter: char| !letter.is_ascii_alphanumeric());
    let asked = match first.into_iter().find(|word| !word.is_empty()) {
        Some("ko") => korean,
        _ => english,
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>CFBundleIdentifier</key><string>industries.ducktape.node.{account}</string>\n\
         <key>CFBundleName</key><string>{NAME}</string>\n\
         <key>CFBundleDisplayName</key><string>{NAME}</string>\n\
         <key>CFBundleExecutable</key><string>ducktape</string>\n\
         <key>CFBundleIconFile</key><string>node</string>\n\
         <key>CFBundlePackageType</key><string>APPL</string>\n\
         <key>CFBundleShortVersionString</key><string>1</string>\n\
         <key>CFBundleVersion</key><string>1</string>\n\
         <key>LSUIElement</key><true/>\n\
         <key>NSLocalNetworkUsageDescription</key><string>{asked}</string>\n\
         </dict></plist>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_is_named_to_the_child_it_starts_and_to_each_core_that_one_becomes() {
        let named = |text: &str| app_of(Some(OsStr::new(text)), 41);
        assert_eq!(app_of(None, 41), None);
        assert_eq!(named("40"), Some(40));
        assert_eq!(named("41:40"), Some(40));
        assert_eq!(named("7:40"), None, "what the node 7 started inherits it");
    }

    #[test]
    fn the_apps_child_takes_over_what_was_left_to_the_app_and_nothing_left_elsewhere() {
        let env = |name: &str| {
            let said = match name {
                "LISTEN_PID" => "40",
                "DUCKTAPE_CORE" => "40:00",
                "DUCKTAPE_STARTED_WITH" => "7:/old/ducktape",
                "DUCKTAPE_KEEPER" => "9",
                _ => return None,
            };
            Some(said.into())
        };
        let taken = [
            ("DUCKTAPE_CORE", "41:00"),
            ("LISTEN_PID", "41"),
            ("DUCKTAPE_KEEPER", "40"),
            ("DUCKTAPE_APP_KEEPER", "40:9"),
            (ANSWERED_BY, "41:40"),
        ];
        let taken = taken.map(|(name, value)| (name, OsString::from(value)));
        assert_eq!(taken_over(40, 41, env), taken);
        let [.., keeper, _, answered] = taken;
        let again = taken_over(40, 41, |name| {
            (name == "DUCKTAPE_KEEPER").then(|| "40".into())
        });
        let bare = taken_over(40, 41, |_| None);
        assert_eq!(bare, [keeper, answered]);
        assert_eq!(
            again, bare,
            "a later core leaves who keeps the app as it is said"
        );
    }

    #[test]
    fn each_accounts_app_has_a_uuid_of_its_own_and_is_else_the_program_it_was_made_of() {
        let commands = |uuid: u128| {
            let mut program = vec![0; 32];
            program[..4].copy_from_slice(&0xfeed_facf_u32.to_le_bytes());
            program[16..20].copy_from_slice(&2_u32.to_le_bytes());
            for (kind, held) in [(0x19_u32, [7; 32].as_slice()), (0x1b, &uuid.to_be_bytes())] {
                program.extend(kind.to_le_bytes());
                program.extend(u32::try_from(8 + held.len()).unwrap().to_le_bytes());
                program.extend(held);
            }
            program.extend([9; 100]);
            program
        };
        let app = |account: u32| {
            let mut program = commands(5);
            known_apart(&mut program, account).unwrap();
            program
        };
        assert_eq!(
            app(501),
            commands(0x9d3a_61c8_2f0b_8e47_a5d2_7c16_0000_01f5)
        );
        assert_eq!(
            app(502),
            commands(0x9d3a_61c8_2f0b_8e47_a5d2_7c16_0000_01f6)
        );
        assert_eq!(known_apart(&mut commands(5)[..80], 501), None);
        assert_eq!(known_apart(b"\x7fELF".to_vec().as_mut(), 501), None);
    }

    #[test]
    fn the_app_asks_in_the_language_its_account_reads_first() {
        let [english, korean] = ASKED;
        for (languages, asked) in [
            ("(\n    \"ko-KR\",\n    \"en-US\"\n)\n", korean),
            ("(\n    ko\n)\n", korean),
            ("(\n    \"en-KR\",\n    \"ko-KR\"\n)\n", english),
            ("(\n    \"kok-IN\"\n)\n", english),
            ("", english),
        ] {
            let plist = plist(501, languages);
            assert!(
                plist.contains(&format!("<string>{asked}</string>")),
                "{languages}"
            );
            assert!(plist.contains("<string>industries.ducktape.node.501</string>"));
        }
    }
}
