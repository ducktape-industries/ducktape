//! The halo setup mints for a network's founder: the operator names the account that owns it, the
//! node joins it to its own network under that account and serves it beside itself, and answers
//! once the halo program lists it or with why serving stopped. A stopped halo stops the node.
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::{Arc, Mutex, PoisonError};

use commonware_runtime::Handle;
use tokio::sync::watch;

use crate::wire::{FounderHalo, Join};
use crate::{Context, Daemon, Error, HaloNode, Result, Workspace};

const TARGET: &str = "ducktape::founder_halo";

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Serving,
    Listed,
    Stopped(String),
}

pub(crate) struct Serving {
    naming: tokio::sync::Mutex<()>,
    held: Mutex<Option<(Handle<()>, watch::Receiver<State>)>>,
    stopped: Arc<watch::Sender<Option<String>>>,
}

impl Default for Serving {
    fn default() -> Serving {
        Serving {
            naming: tokio::sync::Mutex::new(()),
            held: Mutex::new(None),
            stopped: Arc::new(watch::channel(None).0),
        }
    }
}

impl Serving {
    pub(crate) fn stopped(&self) -> watch::Receiver<Option<String>> {
        self.stopped.subscribe()
    }

    fn running(&self) -> Option<watch::Receiver<State>> {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, state) = held.as_ref()?;
        let stopped = matches!(*state.borrow(), State::Stopped(_));
        (!stopped).then(|| state.clone())
    }

    fn spawn<E: Context>(
        &self,
        context: &E,
        halo: Workspace,
        halo_node: HaloNode,
    ) -> watch::Receiver<State> {
        let (state, watched) = watch::channel(State::Serving);
        let stopped = self.stopped.clone();
        let handle = context
            .child("founder_halo")
            .spawn(move |context| async move {
                let why = match served(&context, halo, halo_node, &state).await {
                    Ok(()) => "it ended".to_owned(),
                    Err(why) => why,
                };
                tracing::error!(
                    target: TARGET,
                    event = "founder_halo_stopped",
                    %why,
                    "the founder's halo stopped serving, so the node stops"
                );
                state.send_replace(State::Stopped(why.clone()));
                stopped.send_replace(Some(why));
            });
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Some((handle, watched.clone()));
        watched
    }
}

pub(crate) fn resumed<E: Context>(daemon: &Daemon<E>, workspace: &Workspace) -> Result<()> {
    let Some((halo, halo_node)) = resumable(workspace)? else {
        return Ok(());
    };
    daemon.founder_halo.spawn(&daemon.context, halo, halo_node);
    Ok(())
}

fn resumable(workspace: &Workspace) -> Result<Option<(Workspace, HaloNode)>> {
    if workspace.operator()?.is_none() {
        return Ok(None);
    }
    let halo = workspace.founder_halo();
    let joined = halo.halo_node()?;
    Ok(joined.map(|halo_node| (halo, halo_node)))
}

pub(crate) async fn named<E: Context>(daemon: &Daemon<E>, asked: FounderHalo) -> Result<()> {
    let serving = &daemon.founder_halo;
    let _naming = serving.naming.lock().await;
    let mut state = match serving.running() {
        Some(state) => state,
        None => {
            let workspace = Workspace::at(daemon.dir.clone());
            let halo = workspace.founder_halo();
            let halo_node = match halo.halo_node()? {
                Some(halo_node) => halo_node,
                None => joined(&workspace, &halo, asked.owner).await?,
            };
            serving.spawn(&daemon.context, halo, halo_node)
        }
    };
    let settled = state
        .wait_for(|state| *state != State::Serving)
        .await
        .map(|state| state.clone());
    match settled {
        Ok(State::Listed) => Ok(()),
        Ok(State::Stopped(why)) => Err(Error::Setup(format!("the founder's halo stopped: {why}"))),
        Ok(State::Serving) | Err(_) => {
            Err(Error::Setup("the founder's halo ended unheard".to_owned()))
        }
    }
}

async fn joined(workspace: &Workspace, halo: &Workspace, owner: u64) -> Result<HaloNode> {
    let key = halo.identity()?;
    let port = workspace.http()?.port();
    let node = format!("http://{}", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    crate::setup::joined(halo, &key, Join { node, owner }).await
}

async fn served<E: Context>(
    context: &E,
    halo: Workspace,
    halo_node: HaloNode,
    state: &watch::Sender<State>,
) -> std::result::Result<(), String> {
    let said = |error: &dyn std::fmt::Display| error.to_string();
    let flags = node_home::Settings::default();
    let (http, udp) = node_home::settle_sockets(&halo, &flags).map_err(|error| said(&error))?;
    let http = TcpListener::bind(http).map_err(|error| said(&error))?;
    let udp = UdpSocket::bind(udp).map_err(|error| said(&error))?;
    let (listed, mut hearing) = watch::channel(false);
    let serving = halo_node::serve(context, halo, halo_node, http, udp, listed);
    tokio::pin!(serving);
    loop {
        tokio::select! {
            ended = &mut serving => return ended.map_err(|error| said(&error)),
            heard = hearing.changed() => match heard {
                Ok(()) if *hearing.borrow() => {
                    state.send_replace(State::Listed);
                }
                Ok(()) => {}
                Err(_) if *hearing.borrow() => {
                    return (&mut serving).await.map_err(|error| said(&error));
                }
                Err(_) => {
                    return Err("it runs no placement host, so it never lists itself".to_owned());
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{HaloNode, Workspace};

    #[test]
    fn a_joined_founder_halo_resumes_only_where_the_workspace_names_an_operator() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        assert!(super::resumable(&workspace).unwrap().is_none());
        let joined = HaloNode {
            chain_id: "net".to_owned(),
            peers: Vec::new(),
            owner: 1,
            evict: true,
        };
        workspace.founder_halo().join_as_halo_node(&joined).unwrap();
        assert!(super::resumable(&workspace).unwrap().is_none());
        workspace.set_operator(&[7; 32]).unwrap();
        let (halo, resumed) = super::resumable(&workspace).unwrap().unwrap();
        assert_eq!(resumed.owner, 1);
        assert_eq!(halo.dir(), dir.path().join("halo"));
        let unjoined = tempfile::tempdir().unwrap();
        let founded = Workspace::at(unjoined.path());
        founded.set_operator(&[7; 32]).unwrap();
        assert!(super::resumable(&founded).unwrap().is_none());
    }
}
