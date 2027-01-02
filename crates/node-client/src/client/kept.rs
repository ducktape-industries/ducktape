//! What a client keeps open from one ask to the next: its pool of connections, and the session its
//! heads and follows share. Over ways that move it keeps nothing from before their last move: what it
//! kept may go a way that has ended without having heard so, and an ask sent there is cut once the
//! move its asker then waits for has already come.
use std::sync::Arc;

use super::follows;
use crate::Result;

#[cfg(all(test, unix))]
mod tests;

#[derive(Clone)]
pub(super) struct Kept {
    pub(super) http: reqwest::Client,
    /// Gives each ask under way a connection of its own, by HTTP/1.1. Over HTTP/2 those of `http` share one.
    pub(super) apart: reqwest::Client,
    pub(super) follows: Arc<follows::Shared>,
}

impl Kept {
    pub(super) fn over(http: impl Fn() -> reqwest::ClientBuilder) -> Result<Kept> {
        Ok(Kept {
            http: http().build()?,
            apart: http().http1_only().build()?,
            follows: Arc::default(),
        })
    }
}

#[derive(Clone)]
pub(super) enum Keeping {
    Always(Kept),
    #[cfg(unix)]
    UntilMoved(Arc<std::sync::Mutex<UntilMoved>>),
}

impl Keeping {
    pub(super) fn kept(&self) -> Result<Kept> {
        match self {
            Keeping::Always(kept) => Ok(kept.clone()),
            #[cfg(unix)]
            Keeping::UntilMoved(held) => held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .kept(),
        }
    }
}

#[cfg(unix)]
pub(super) struct UntilMoved {
    path: std::path::PathBuf,
    moves: tokio::sync::watch::Receiver<u64>,
    kept: Kept,
}

#[cfg(unix)]
impl UntilMoved {
    pub(super) fn over(
        path: std::path::PathBuf,
        moves: tokio::sync::watch::Receiver<u64>,
    ) -> Result<UntilMoved> {
        let kept = over_unix(&path)?;
        Ok(UntilMoved { path, moves, kept })
    }

    fn kept(&mut self) -> Result<Kept> {
        let moved = self.moves.has_changed().unwrap_or(false);
        if moved {
            self.kept = over_unix(&self.path)?;
            self.moves.mark_unchanged();
        }
        Ok(self.kept.clone())
    }
}

#[cfg(unix)]
pub(super) fn over_unix(path: &std::path::Path) -> Result<Kept> {
    Kept::over(|| reqwest::Client::builder().unix_socket(path))
}
