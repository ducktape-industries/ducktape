use std::ops::Deref;
use std::sync::{Arc, Weak};

use commonware_runtime::tokio::Context;
use host::Layer;
use noded::Daemon;

#[derive(Clone)]
pub struct Client {
    client: noded::Client,
    daemon: Option<Weak<Daemon<Context>>>,
}

impl Client {
    pub fn daemon(&self) -> Arc<Daemon<Context>> {
        self.daemon.as_ref().unwrap().upgrade().unwrap()
    }

    pub async fn state_value(&self, program: &str, key: &[u8]) -> noded::Result<Option<Vec<u8>>> {
        let view = self.daemon().view()?;
        let source = view.source();
        let Some(place) = source.place_of(program) else {
            return Ok(None);
        };
        Ok(source.view(Layer::Confirmed).get(&place, key).unwrap())
    }
}

impl Deref for Client {
    type Target = noded::Client;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl From<String> for Client {
    fn from(base: String) -> Self {
        Self {
            client: noded::Client::new(base),
            daemon: None,
        }
    }
}

impl From<(String, Arc<Daemon<Context>>)> for Client {
    fn from((base, daemon): (String, Arc<Daemon<Context>>)) -> Self {
        Self {
            client: noded::Client::new(base),
            daemon: Some(Arc::downgrade(&daemon)),
        }
    }
}
