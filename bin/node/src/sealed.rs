//! A value that leaves this computer sealed and is opened on it: `seal` seals what is typed or piped
//! to a node, for one program there, and `open` opens what was sealed to the active wallet. Neither
//! asks a node, and the value is never an argument, which shells and process lists keep.
use std::io::{IsTerminal as _, Read as _};
use std::path::PathBuf;

use clap::Args;
use noded::Workspace;

use crate::{Sentence as _, emit, password, typed};

#[derive(Args)]
pub(crate) struct Opening {
    #[arg(help = "the sealed value in hex, as a program's answer holds it [default: from stdin]")]
    sealed: Option<String>,
    #[arg(long, help = "print the value on this terminal")]
    show: bool,
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with = "show",
        help = "write the value to a new file that this user alone reads"
    )]
    to: Option<PathBuf>,
}

pub(crate) fn seal(program: &str, node: &str, to: Option<&str>) -> Result<(), String> {
    let sealed = halo_node::sealed_for(node, program, to, value()?)?;
    println!("{}", hex::encode(sealed));
    Ok(())
}

fn value() -> Result<Vec<u8>, String> {
    let stdin = std::io::stdin();
    match stdin.is_terminal() {
        true => halo_node::value_given(&typed::unseen(&stdin, "the value, on one line")?[..]),
        false => halo_node::value_given(stdin.lock()),
    }
}

fn recipient_secret(workspace: &Workspace) -> Result<keystore::kind::Seed, String> {
    let wallet = keystore::wallet::active_user_key(workspace.dir())?;
    keystore::userkey::recipient_secret_at(&wallet, &password()?)
}

pub(crate) fn recipient(workspace: &Workspace) -> Result<String, String> {
    let secret = recipient_secret(workspace)?;
    Ok(hex::encode(delivery::public(&secret)))
}

pub(crate) fn open(workspace: &Workspace, opening: Opening) -> Result<(), String> {
    let on_screen = std::io::stdout().is_terminal() && opening.to.is_none();
    let not_asked_to_show = on_screen && !opening.show;
    if not_asked_to_show {
        return Err("the value would stand on this terminal: --show prints it there, --to FILE writes it to a new file, and a pipe takes its bytes".to_owned());
    }
    let sealed = hex::decode(sealed(opening.sealed)?.trim())
        .map_err(|error| format!("a sealed value is hex: {error}"))?;
    let secret = recipient_secret(workspace)?;
    let value = delivery::age::open(&secret, &sealed)
        .map_err(|refused| format!("the active wallet does not open this value: {refused}"))?;
    match opening.to {
        Some(file) => keystore::new_file(&file, &value)
            .map_err(|error| format!("{}: {error}", file.display())),
        None if on_screen => shown(value),
        None => emit(&value),
    }
}

fn sealed(given: Option<String>) -> Result<String, String> {
    let stdin = std::io::stdin();
    if let Some(sealed) = given {
        return Ok(sealed);
    }
    if stdin.is_terminal() {
        return Err("give the sealed value in hex, or on stdin".to_owned());
    }
    let mut sealed = String::new();
    stdin.lock().read_to_string(&mut sealed).sentence()?;
    Ok(sealed)
}

fn shown(value: Vec<u8>) -> Result<(), String> {
    let moves_the_screen = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
    let text = String::from_utf8(value).ok();
    let text = text.filter(|text| !text.contains(moves_the_screen));
    let text = text.ok_or("the value is no plain text: --to FILE writes it to a new file")?;
    println!("{text}");
    Ok(())
}
