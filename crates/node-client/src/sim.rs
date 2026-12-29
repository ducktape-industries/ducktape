//! A node in the test's own process, for a test of whoever asks one: an ask calls the node's routes, and a
//! socket reaches them over a pipe, so nothing between the two waits for the machine, and a panic of the
//! routes as they are asked is a panic of whoever asked.
use std::io;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use tokio::io::DuplexStream;
use tokio_tungstenite::tungstenite::http::Uri;
use tower::ServiceExt as _;

use crate::client::Client;
use crate::client::way::{Answering, Duplex, Opening, Way};

const PIPE_BYTES: usize = 64 << 10;
const AT: &str = "http://node";

pub fn client(routes: Router) -> Client {
    Client::by(way(routes), AT)
}

pub fn way(routes: Router) -> Arc<dyn Way> {
    Arc::new(Within(routes))
}

#[derive(Debug)]
struct Within(Router);

impl Way for Within {
    fn ask(&self, _: &reqwest::Client, asked: reqwest::Request) -> Answering {
        let routes = self.0.clone();
        Box::pin(async move {
            let mut asked = Request::<reqwest::Body>::try_from(asked)?.map(Body::new);
            if let Some(at) = asked.uri().path_and_query().cloned() {
                *asked.uri_mut() = at.into();
            }
            let Ok(answer) = routes.oneshot(asked).await;
            let sent = |body: Body| reqwest::Body::wrap_stream(body.into_data_stream());
            Ok(answer.map(sent).into())
        })
    }

    fn open<'a>(&'a self, _: &'a Uri) -> Opening<'a> {
        let (near, far) = tokio::io::duplex(PIPE_BYTES);
        let serving = axum::serve(Pipe(Some(far)), self.0.clone());
        tokio::spawn(serving.into_future());
        Box::pin(async move { Ok(Box::new(near) as Box<dyn Duplex>) })
    }
}

/// The one stream a socket is served on.
struct Pipe(Option<DuplexStream>);

impl axum::serve::Listener for Pipe {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.take() {
            Some(far) => (far, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}
