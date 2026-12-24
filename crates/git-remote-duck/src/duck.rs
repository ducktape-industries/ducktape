// `git duck`: setting git up for duck:// remotes. `login` records which node serves a chain in
// git's config (duck.<label>-<salt>.node) and puts this machine's git key on an account.

use std::process::{Command, ExitCode};

use abi::HashKind;
use clap::{Args, Parser, Subcommand};
use ducklink::ChainId;
use keystore::Kind;

use crate::chain::{Remote, config_key, forge_link, recorded, serves};
use crate::keys;
use crate::link;
use crate::node::{Node, git_key};

#[derive(Parser)]
#[command(
    name = "git duck",
    bin_name = "git duck",
    about = "set git up for duck:// remotes: the node of a chain, and this machine's git key on your account"
)]
struct Cli {
    #[command(subcommand)]
    verb: Verb,
}

#[derive(Args)]
struct Scope {
    #[arg(
        long,
        conflicts_with = "local",
        help = "this user's git config [default]"
    )]
    global: bool,
    #[arg(long, help = "this repository's git config")]
    local: bool,
}

impl Scope {
    fn flag(&self) -> &'static str {
        match self.local {
            true => "--local",
            false => "--global",
        }
    }
}

#[derive(Subcommand)]
enum Verb {
    #[command(
        about = "record NODE_URL as its chain's node, then put this machine's git key on your account: approve it from a device already on it"
    )]
    Login {
        node_url: String,
        #[command(flatten)]
        scope: Scope,
        #[arg(long, help = "record the node only: clone and fetch need no key")]
        read_only: bool,
        #[arg(
            long,
            value_name = "NUMBER",
            conflicts_with = "read_only",
            help = "put the key on your agent NUMBER (a bot, CI) instead: paste the key request it shows in the app, under your name, Account settings, My agents, or send it as the agent's manager with `ducktape op identity`"
        )]
        agent: Option<u64>,
        #[arg(
            long,
            conflicts_with = "read_only",
            help = "the scheme of a key made now, ed25519 or ml_dsa65 [default: ml_dsa65]"
        )]
        scheme: Option<Kind>,
    },
    #[command(about = "each chain git knows a node of: the node, its key here, the account")]
    Status,
    #[command(about = "forget CHAIN's node and this machine's git key for it")]
    Logout {
        #[arg(help = "<label>-<salt>, or a duck:// link on the chain")]
        chain: String,
        #[command(flatten)]
        scope: Scope,
        #[arg(
            long,
            help = "take the key off its account first (the key removes itself)"
        )]
        remove: bool,
    },
    #[command(about = "create REPO in forge, owned by your account")]
    Create {
        #[arg(help = "a duck:// link, or a name when git knows one chain")]
        repo: String,
    },
}

pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(sentence) => {
            eprintln!("git duck: {sentence}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    match cli.verb {
        Verb::Login {
            node_url,
            scope,
            read_only,
            agent,
            scheme,
        } => login(&node_url, &scope, read_only, agent, scheme).await,
        Verb::Status => status().await,
        Verb::Logout {
            chain,
            scope,
            remove,
        } => logout(&chain, &scope, remove).await,
        Verb::Create { repo } => create(&repo).await,
    }
}

async fn login(
    url: &str,
    scope: &Scope,
    read_only: bool,
    agent: Option<u64>,
    scheme: Option<Kind>,
) -> Result<(), String> {
    let base = url.trim_end_matches('/');
    let status = crate::node::client(base)?
        .status()
        .await
        .map_err(|error| format!("{base} did not answer: {}", crate::with_causes(&error)))?;
    let chain = ChainId::of(&status.network, &status.genesis).ok_or_else(|| {
        format!(
            "{base} names its network {:?}, which no chain id holds",
            status.network
        )
    })?;
    git_config(&[scope.flag(), &config_key(&chain), base])?;
    println!(
        "{base} is the node of {chain} (git config {} {})",
        scope.flag(),
        config_key(&chain)
    );
    if read_only {
        println!(
            "clone and fetch need no key: git clone {}",
            forge_link(
                chain.authority(),
                status.roles.get(abi::role::FORGE).map(String::as_str),
                "<repo>"
            )
        );
        return Ok(());
    }
    let node = Node::of(&chain, keys::open_or_make(&chain, scheme)?).await?;
    let fingerprint = device_code::fingerprint(&node.key());
    if let Some(account) = link::account_of(&node, node.key()).await? {
        println!("this machine's git key ({fingerprint}) is on account {account} already");
        return Ok(());
    }
    if let Some(agent) = agent {
        let label = link::label();
        let request = link::agent_request(&node, agent, &label).await?;
        println!("In the app, press your name and Account settings. Under My agents pick account");
        println!("{agent}, press Add a key and paste this key request:");
        println!();
        println!("{request}");
        println!();
        println!(
            "Without the app, its manager sends it from a terminal, with REQUEST set to it and"
        );
        println!("ACCOUNT to the folder of the manager's wallet:");
        println!();
        let ducktape = format!("ducktape --workspace \"$ACCOUNT\" --node {base}");
        println!("    {ducktape} decode identity \"$REQUEST\" > key.json");
        println!("    {ducktape} op identity \"$(cat key.json)\" --land");
        println!();
        println!("Waiting for the key to be on agent {agent}…");
        link::await_account(&node, agent).await?;
        println!("this machine's git key ({fingerprint}) is on agent {agent} as \"{label}\"");
        return Ok(());
    }
    let request = link::Request::make(&node).await?;
    println!("On a device already on your account, add another device and type:");
    println!();
    println!("    {}", request.code());
    println!();
    println!("Check that it shows this key's fingerprint: {fingerprint}");
    println!("Waiting for the approval. The code works for as long as this waits…");
    let label = link::label();
    let asked = request.number();
    let ended = tokio::select! {
        joined = request.join(&label) => joined,
        Ok(()) = tokio::signal::ctrl_c() => Err("stopped before a device approved the key".into()),
    };
    let account = match ended {
        Ok(account) => link::called(&node, account).await,
        Err(sentence) => {
            link::stop_asking(&node, asked).await;
            return Err(sentence);
        }
    };
    println!("this machine's git key is on account {account} as \"{label}\"");
    println!("If that account is not yours, take the key off: git duck logout --remove {chain}");
    Ok(())
}

async fn status() -> Result<(), String> {
    let chains = recorded_chains()?;
    if chains.is_empty() {
        println!("git knows no node of any chain: git duck login <node-url>");
        return Ok(());
    }
    for (chain, base) in chains {
        println!("{chain}");
        let reached = crate::node::client(base.clone())?.status().await;
        match &reached {
            Ok(status) if serves(status, &chain) => {
                println!("  node     {base} (height {})", status.height)
            }
            Ok(_) => println!("  node     {base} (serves another chain)"),
            Err(error) => println!(
                "  node     {base} (did not answer: {})",
                crate::with_causes(error)
            ),
        }
        let key = keys::open(&chain);
        match &key {
            Ok(Some(key)) => {
                println!("  key      {}", device_code::fingerprint(&key.public_key()))
            }
            Ok(None) => println!("  key      none here (read only): git duck login {base}"),
            Err(sentence) => println!("  key      {sentence}"),
        }
        let account = match (reached, key) {
            (Ok(status), Ok(Some(key))) if serves(&status, &chain) => {
                let node = Node::of(&chain, key).await?;
                match link::account_of(&node, node.key()).await? {
                    Some(account) => format!("{account}"),
                    None => format!("not linked: git duck login {base}"),
                }
            }
            _ => "unknown".into(),
        };
        println!("  account  {account}");
    }
    Ok(())
}

async fn logout(chain: &str, scope: &Scope, remove: bool) -> Result<(), String> {
    let chain = match Remote::parse(chain) {
        Ok(remote) => remote.chain,
        Err(_) => chain
            .parse::<ChainId>()
            .map_err(|refused| refused.sentence)?,
    };
    let key = keys::open(&chain)?;
    let mut account = None;
    if let Some(key) = &key {
        match Node::of(&chain, key.clone()).await {
            Ok(node) => {
                account = link::account_of(&node, node.key()).await?;
                if remove && let Some(number) = account {
                    let removal = link::remove_key(number, &node.key());
                    node.land(node.identity(), &removal)
                        .await
                        .map_err(|failure| {
                            format!("identity kept the key on account {number}: {failure}")
                        })?;
                    println!("took this machine's git key off account {number}");
                    account = None;
                }
            }
            Err(sentence) if remove => {
                return Err(format!("{sentence}; the key stays here and on its account"));
            }
            Err(_) => {}
        }
    }
    let unset = git_config(&[scope.flag(), "--unset", &config_key(&chain)]);
    match unset {
        Ok(()) => println!("forgot the node of {chain} (git config {})", scope.flag()),
        Err(_) => println!("git config {} records no node of {chain}", scope.flag()),
    }
    if keys::forget(&chain)? {
        println!("forgot this machine's git key for {chain}");
    }
    if let (Some(key), Some(number)) = (key, account) {
        println!(
            "The key ({}) stays on account {number} until a key on the account removes it \
             (identity's RemoveKey: a key removes itself or one added after it); the app has \
             no control for that yet, so `git duck logout --remove` takes a key off before \
             forgetting it.",
            device_code::fingerprint(&key.public_key())
        );
    }
    Ok(())
}

async fn create(repo: &str) -> Result<(), String> {
    let (chain, linked) = match repo.starts_with("duck://") {
        true => {
            let remote = Remote::parse(repo)?;
            (remote.chain.clone(), Some(remote))
        }
        false => {
            let chains = recorded_chains()?;
            let [(chain, _)] = chains.as_slice() else {
                let known: Vec<String> =
                    chains.iter().map(|(chain, _)| chain.to_string()).collect();
                return Err(format!(
                    "git knows a node of {} chains ({}): name the repository by its link, git duck create {}",
                    known.len(),
                    known.join(", "),
                    forge_link("<label>-<salt>", None, repo)
                ));
            };
            (chain.clone(), None)
        }
    };
    let node = Node::of(&chain, git_key(&chain)?).await?;
    let remote = match linked {
        Some(remote) => remote,
        None => match node.forge() {
            Some(forge) => Remote::of(&chain, forge, repo)?,
            None => {
                return Err(format!(
                    "{chain} binds no program to the {} role: name the repository by its link, git duck create {}",
                    abi::role::FORGE,
                    forge_link(chain.authority(), None, repo)
                ));
            }
        },
    };
    if link::account_of(&node, node.key()).await?.is_none() {
        return Err(format!(
            "this machine's git key is on no account of {}: git duck login {}",
            remote.chain,
            node.base()
        ));
    }
    let hash = object_format()?;
    match created(&node, &remote, hash).await? {
        true => println!(
            "created {} ({}); git push {} main",
            remote.link(),
            format_name(hash),
            remote.link()
        ),
        false => println!("{} exists already", remote.link()),
    }
    Ok(())
}

fn object_format() -> Result<HashKind, String> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-object-format"])
        .output()
        .map_err(|error| format!("git rev-parse: {error}"))?;
    let outside_a_repository = output.status.code() == Some(128);
    if outside_a_repository {
        return Ok(HashKind::Sha256);
    }
    if !output.status.success() {
        return Err(format!(
            "git rev-parse: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "sha1" => Ok(HashKind::Sha1),
        "sha256" => Ok(HashKind::Sha256),
        other => Err(format!(
            "this repository's object format {other} is not one forge holds"
        )),
    }
}

fn format_name(hash: HashKind) -> &'static str {
    match hash {
        HashKind::Sha1 => "sha1",
        HashKind::Sha256 => "sha256",
    }
}

fn recorded_chains() -> Result<Vec<(ChainId, String)>, String> {
    let output = Command::new("git")
        .args(["config", "--get-regexp", r"^duck\..*\.node$"])
        .output()
        .map_err(|error| format!("git config: {error}"))?;
    if output.status.code() == Some(1) {
        return Ok(Vec::new());
    }
    if !output.status.success() {
        return Err(format!(
            "git config: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut chains = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((key, _)) = line.split_once(' ') else {
            continue;
        };
        let Some(authority) = key
            .strip_prefix("duck.")
            .and_then(|rest| rest.strip_suffix(".node"))
        else {
            continue;
        };
        if let Ok(chain) = authority.parse::<ChainId>()
            && let Some(base) = recorded(&chain)?
            && !chains.iter().any(|(known, _)| *known == chain)
        {
            chains.push((chain, base));
        }
    }
    Ok(chains)
}

fn git_config(args: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .arg("config")
        .args(args)
        .output()
        .map_err(|error| format!("git config: {error}"))?;
    match output.status.success() {
        true => Ok(()),
        false => Err(format!(
            "git config {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

async fn created(node: &Node, remote: &Remote, hash: abi::HashKind) -> Result<bool, String> {
    let query = crate::forge::Query::Repo {
        repo: remote.repo.clone(),
    };
    match node.ask(&remote.program, &query).await {
        Ok(_) => Ok(false),
        Err(crate::Failure::Refused(refusal)) if refusal.reason == abi::reason::NOT_FOUND => {
            let create = crate::forge::Op::Create {
                repo: remote.repo.clone(),
                hash: hash.into(),
            };
            node.land(&remote.program, &create)
                .await
                .map_err(|failure| format!("create {}: {failure}", remote.repo))?;
            Ok(true)
        }
        Err(failure) => Err(failure.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;
    use crate::commands::{self, Place, Written, stands_in};

    fn unread_link(written: &Written) -> Option<String> {
        written
            .words
            .iter()
            .filter(|word| word.starts_with("duck://") && !stands_in(word))
            .find_map(|link| Remote::parse(link).err())
    }

    fn unread_verb(written: &Written) -> Option<String> {
        let (called, rest) = written.words.split_first()?;
        if called != "duck" {
            return None;
        }
        let line = std::iter::once("git duck").chain(rest.iter().map(String::as_str));
        let error = Cli::try_parse_from(line).err()?;
        let left_to_the_reader = written.words.iter().any(|word| stands_in(word));
        let stands = match error.kind() {
            ErrorKind::DisplayHelp => true,
            ErrorKind::ValueValidation => left_to_the_reader,
            ErrorKind::MissingRequiredArgument
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                written.place == Place::Mention
            }
            _ => false,
        };
        (!stands).then(|| error.to_string())
    }

    #[test]
    fn every_git_command_in_the_documents_names_links_and_verbs_this_helper_takes() {
        let written = commands::of("git");
        assert!(!written.is_empty());
        let refused: Vec<String> = written
            .iter()
            .filter_map(|one| {
                let why = unread_link(one).or_else(|| unread_verb(one))?;
                Some(format!("{} git {}: {why}", one.at, one.words.join(" ")))
            })
            .collect();
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }
}
