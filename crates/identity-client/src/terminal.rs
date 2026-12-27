// A command's key let onto an account by a code: shown on the terminal, waited on, and its request
// taken back however the command ends without a join. All of it goes to stderr, since what a command
// answers is on stdout.

use device_code::{Code, Fault, Holder, Landed, Network as _, Next, Unjoined};

use crate::Identity;
use crate::stops::Stops;

/// Puts `identity`'s key on the account whose device answers the code that `shows` words, listed there
/// under `label`; `begins` is what each line this prints starts with. A command this returns to ends at
/// the next signal.
pub async fn join(
    identity: &Identity,
    label: &str,
    begins: &str,
    shows: impl FnOnce(&Code) -> String,
) -> Result<Holder, String> {
    let mut stops = Stops::listened_for()?;
    let landed = Landed::ask(identity).await;
    let landed = landed.map_err(|why| why.to_string())?;
    let request = landed.request();
    let ended = tokio::select! {
        joined = joined(identity, landed, label, begins, shows) => joined.map_err(|why| why.to_string()),
        () = stops.heard() => Err("stopped while it waited to be approved".into()),
    };
    match &ended {
        Ok(_) => stops.end_the_program_from_here_on(),
        Err(_) => take_back(identity, request, begins).await,
    }
    ended
}

async fn joined(
    identity: &Identity,
    landed: Landed,
    label: &str,
    begins: &str,
    shows: impl FnOnce(&Code) -> String,
) -> Result<Holder, Unjoined<String>> {
    let mut joining = landed.found(identity).await?;
    eprintln!("{}", shows(joining.code()));
    loop {
        let next = joining.next(identity, async |consent| {
            identity.add_key(label, &consent).await
        });
        match next.await? {
            Next::Joined(holder) => return Ok(holder),
            Next::Again(why @ Unjoined::NotTaken(..)) => return Err(why),
            Next::Again(why) => eprintln!("{begins}{why}"),
        }
    }
}

async fn take_back(identity: &Identity, request: u64, begins: &str) {
    if let Err(Fault::Failed(why)) = identity.stop_asking(request).await {
        eprintln!("{begins}the code still stands, and nothing here answers to it: {why}");
    }
}

/// What an account lists a command's key as: the command, and the computer it runs on.
pub fn label(command: &str) -> String {
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => format!("{command} ({host})"),
        None => command.to_owned(),
    }
}
