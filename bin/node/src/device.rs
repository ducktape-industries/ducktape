//! `ducktape device`: an account's next device, by the code it shows. `join` asks and shows a code,
//! `add` takes the code another device shows, whichever client shows or takes it: each sends
//! identity the same ops.
use std::io::IsTerminal as _;
use std::sync::Arc;

use abi::role;
use clap::Subcommand;
use device_code::{Code, Network as _, Request, fingerprint};
use identity_client::{Identity, Live, Tool};
use noded::{Client, Workspace};

use crate::{CLIENT, Sentence as _, json, said, signer};

#[derive(Subcommand)]
pub enum DeviceVerb {
    #[command(
        about = "put the active wallet key on an account you have already: it shows a code, waits \
                 until you type it on a device of that account and prints the account's number"
    )]
    Join,
    #[command(
        about = "let the device that shows this code onto the active wallet's account: it says \
                 which key asks and what that key may do, and signs once you agree"
    )]
    Add {
        #[arg(help = "the 8 letters the device shows, like KQ4M-9XPT")]
        code: String,
        #[arg(
            long,
            value_name = "KEY",
            help = "agree without being asked, if the key that asks is this one, as the device \
                    shows it under its code: \"1A2B 3C4D\""
        )]
        fingerprint: Option<String>,
    },
}

pub async fn talk(workspace: &Workspace, client: &Client, verb: DeviceVerb) -> Result<(), String> {
    let identity = identity(workspace, client).await?;
    let account = match verb {
        DeviceVerb::Join => join(&identity).await?,
        DeviceVerb::Add { code, fingerprint } => {
            add(&identity, &code, fingerprint.as_deref()).await?
        }
    };
    println!("{account}");
    Ok(())
}

async fn identity(workspace: &Workspace, client: &Client) -> Result<Identity, String> {
    let status = client.status().await.sentence()?;
    let interface = json::of_role(workspace, client, &status, role::IDENTITY).await?;
    let program = (status.roles.bound(role::IDENTITY)).map_err(|refusal| refusal.sentence)?;
    let live = Live {
        program: program.clone(),
        network: status.network.clone(),
        interface: Arc::new(interface),
    };
    let tool = Tool {
        name: CLIENT,
        words: said,
    };
    Ok(Identity::of(client.clone(), signer(workspace)?, tool, live))
}

async fn join(identity: &Identity) -> Result<u64, String> {
    let (network, key) = (identity.name(), fingerprint(&identity.key()));
    if let Some(on) = identity.holder(&identity.key()).await.sentence()? {
        eprintln!(
            "this wallet key ({key}) is on {} (account {}) already",
            on.name, on.account
        );
        return Ok(on.account);
    }
    let shows = |code: &Code| asks(network, code, &key);
    let on =
        identity_client::join(identity, &identity_client::label("ducktape"), "", shows).await?;
    eprintln!(
        "approved: this wallet key now acts as {} (account {})",
        on.name, on.account
    );
    Ok(on.account)
}

fn asks(network: &str, code: &Code, key: &str) -> String {
    format!(
        "this wallet key is on no account of {network} yet\n\
         type this code on a device that is on your account\n\n    \
         {code}\n\n\
         in the Ducktape app, \"Add a device\u{2026}\" in the account menu takes it; in a terminal, `ducktape device add {code}`\n\
         it shows this key before you approve it: {key}\n\
         waiting"
    )
}

async fn add(identity: &Identity, typed: &str, expected: Option<&str>) -> Result<u64, String> {
    let network = identity.name();
    let Some(on) = identity.holder(&identity.key()).await.sentence()? else {
        return Err(format!(
            "this wallet key is on no account of {network}: `ducktape device join` puts it on one you have"
        ));
    };
    let request = Request::find(identity, typed).await.sentence()?;
    let key = request.fingerprint();
    eprintln!(
        "a device asks to join {} (account {}) on {network}. Its key is {key}: the device shows the same under its code",
        on.name, on.account
    );
    eprintln!(
        "on the account it acts as you everywhere on this network: it reads what you may read and signs what you may sign, until a key that was there before it, such as this one, takes it off"
    );
    agreed(&key, expected)?;
    request.approve(identity, on.account).await.sentence()?;
    eprintln!(
        "approved, waiting for the device to join. If it says the code does not match, stop this and run it again with the code it shows"
    );
    request.let_in(identity, on.account).await.sentence()?;
    eprintln!("the device with the key {key} is on the account");
    Ok(on.account)
}

fn agreed(asking: &str, expected: Option<&str>) -> Result<(), String> {
    if let Some(expected) = expected {
        return match same_key(asking, expected) {
            true => Ok(()),
            false => Err(format!(
                "the key that asks is {asking}, not {expected}: nothing was approved"
            )),
        };
    }
    let asked = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    if !asked {
        return Err(format!(
            "no terminal asks you here: if the device shows {asking}, run this again with --fingerprint \"{asking}\""
        ));
    }
    let agrees = dialoguer::Confirm::new()
        .with_prompt("let it in?")
        .default(false)
        .interact()
        .sentence()?;
    match agrees {
        true => Ok(()),
        false => Err("nothing was approved".into()),
    }
}

fn same_key(asking: &str, given: &str) -> bool {
    let letters = |key: &str| -> String {
        let letters = key.chars().filter(|letter| !letter.is_whitespace());
        letters.map(|letter| letter.to_ascii_uppercase()).collect()
    };
    letters(asking) == letters(given)
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{DeviceVerb, agreed};
    use crate::{Cli, Verb};

    #[test]
    fn a_device_is_let_in_unasked_only_by_the_key_it_shows() {
        let shown = "1A2B 3C4D";
        for given in ["1A2B 3C4D", "1a2b3c4d", " 1A2B  3c4d "] {
            assert_eq!(agreed(shown, Some(given)), Ok(()), "{given:?}");
        }
        for given in ["1A2B 3C4E", "1A2B", ""] {
            let refused = agreed(shown, Some(given)).unwrap_err();
            assert!(refused.contains(shown), "{refused}");
        }
    }

    #[test]
    fn a_code_is_given_as_the_device_shows_it() {
        let line = [
            "ducktape",
            "device",
            "add",
            "KQ4M-9XPT",
            "--fingerprint",
            "1A2B 3C4D",
        ];
        let Verb::Device(DeviceVerb::Add { code, fingerprint }) =
            Cli::try_parse_from(line).unwrap().verb
        else {
            panic!("another command");
        };
        assert_eq!(code, "KQ4M-9XPT");
        assert_eq!(fingerprint.as_deref(), Some("1A2B 3C4D"));
    }
}
