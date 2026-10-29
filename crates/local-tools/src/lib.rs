//! An agent's tools on the computer its node runs on: bash, stop, read, write, edit, grep and glob
//! for one folder, served on a loopback port the node's egress forwards to, each call checked
//! against the chain first and run in a child (`tool`, the binary's verb) of its own.
mod chain;
mod fence;
mod files;
mod http;
mod runs;
mod search;
mod serve;

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

pub use chain::{Chain, Expect, PROGRAM};
pub use fence::answer as tool;

pub const VERB: &str = "tool";

pub struct Serving {
    pub address: SocketAddr,
    service: Arc<serve::Service>,
    drain: serve::Drain,
    thread: Option<JoinHandle<()>>,
}

pub fn start(
    chain: Box<dyn Chain>,
    expect: Expect,
    dir: PathBuf,
    taken: PathBuf,
) -> anyhow::Result<Serving> {
    let tools = fence::Tools::open(dir, runs::logs())?;
    let node = chain::Node::new(chain, expect);
    let service = serve::Service::new(node, tools, runs::Pace::Every, Some(taken))?;
    let service = Arc::new(service);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    let drain = serve::Drain::default();
    let (serving, draining) = (Arc::clone(&service), drain.clone());
    let thread = std::thread::spawn(move || serve::serve(listener, serving, &draining));
    Ok(Serving {
        address,
        service,
        drain,
        thread: Some(thread),
    })
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.service.stop(&self.drain);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
