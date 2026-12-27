// `git duck`: setting git up for duck:// remotes by hand, where a clone and a first push do not do it by themselves: a
// server, a bot's key, another node. `login` records which node serves a chain in git's config
// (duck.<label>-<salt>.node) and puts this machine's git key on an account.

use std::process::{Command, ExitCode};

use abi::HashKind;
use clap::{Args, Parser, Subcommand};
use ducklink::ChainId;
use keystore::Kind;

use crate::chain::{Remote, config_key, forge_link, node_of};
use crate::keys;
use crate::link;
use crate::node::Node;

const KNOWN: &str = r"^(duck\..*\.node|remote\..*\.(push)?url)$";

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
        about = "record NODE_URL as its chain's node, then put this machine's git key on your account, as the first push does by itself: type the code it shows in the app"
    )]
    Login {
        node_url: String,
        #[command(flatten)]
        scope: Scope,
        #[arg(long, help = "record the node only, and put no key on an account")]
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
    #[command(
        about = "each chain git knows here, by its settings and this repository's remotes: the node, its key here, the account"
    )]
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
            "a clone reads from it: git clone {}",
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
    link::join(&node, &chain, "this ends by itself").await
}

async fn status() -> Result<(), String> {
    let chains = known_chains()?;
    if chains.is_empty() {
        println!(
            "git knows no network here: run this in a repository whose remote is a duck:// link"
        );
        return Ok(());
    }
    for chain in chains {
        println!("{chain}");
        let reached = node_of(&chain).await;
        match &reached {
            Ok((client, status)) => {
                println!("  node     {} (height {})", client.base(), status.height)
            }
            Err(sentence) => println!("  node     {sentence}"),
        }
        let key = keys::open(&chain);
        match &key {
            Ok(Some(key)) => {
                println!("  key      {}", device_code::fingerprint(&key.public_key()))
            }
            Ok(None) => println!("  key      none here yet: the first push makes one"),
            Err(sentence) => println!("  key      {sentence}"),
        }
        let account = match (reached, key) {
            (Ok(_), Ok(Some(key))) => {
                let node = Node::of(&chain, key).await?;
                match link::account_of(&node, node.key()).await? {
                    Some(account) => format!("{account}"),
                    None => "none yet: the next push asks to join yours".into(),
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
            let chains = known_chains()?;
            let [chain] = chains.as_slice() else {
                let known: Vec<String> = chains.iter().map(ChainId::to_string).collect();
                return Err(format!(
                    "git knows {} chains here ({}): name the repository by its link, git duck create {}",
                    known.len(),
                    known.join(", "),
                    forge_link("<label>-<salt>", None, repo)
                ));
            };
            (chain.clone(), None)
        }
    };
    let again = format!("`git duck create {repo}`");
    let node = link::signing(&chain, "the repository is made right after", &again).await?;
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

fn known_chains() -> Result<Vec<ChainId>, String> {
    let output = Command::new("git")
        .args(["config", "--get-regexp", KNOWN])
        .output()
        .map_err(|error| format!("git config: {error}"))?;
    match output.status.code() {
        Some(0) => Ok(chains_in(&String::from_utf8_lossy(&output.stdout))),
        Some(1) => Ok(Vec::new()),
        _ => Err(format!(
            "git config: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn chains_in(settings: &str) -> Vec<ChainId> {
    let mut chains = Vec::new();
    for (key, value) in settings.lines().filter_map(|line| line.split_once(' ')) {
        let named = key
            .strip_prefix("duck.")
            .and_then(|rest| rest.strip_suffix(".node"));
        let chain = match named {
            Some(authority) => authority.parse().ok(),
            None => Remote::parse(value).ok().map(|remote| remote.chain),
        };
        chains.extend(chain.filter(|chain| !chains.contains(chain)));
    }
    chains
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
            let made = node.returned::<serde_json::Value>(&remote.program, &create);
            made.await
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
    fn git_knows_a_chain_by_a_node_its_settings_name_and_by_a_remote_once() {
        let settings = "duck.dognet-b5b6ea90.node http://127.0.0.1:1\n\
                        remote.origin.url duck://catnet-725bcad1/@ducktape-industries/forge/site\n\
                        remote.origin.pushurl duck://dognet-b5b6ea90/forge/site\n\
                        remote.other.url git@example.com:site.git\n\
                        remote.empty.url\n";
        let chains = chains_in(settings);
        let named: Vec<String> = chains.iter().map(ChainId::authority).collect();
        assert_eq!(named, ["dognet-b5b6ea90", "catnet-725bcad1"]);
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
