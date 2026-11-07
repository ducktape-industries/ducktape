//! The web app a node serves at `/`: the workspace's `web` folder, filled at start from a folder or from the
//! archive the build names, and served with its precompressed copies, every path no route takes reading its page.
use std::path::{Path, PathBuf};

use tower_http::services::{ServeDir, ServeFile};

use crate::{Result, Workspace};

const FOLDER: &str = "web";
const PAGE: &str = "index.html";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Folder(PathBuf),
    Archive { url: String, sha256: [u8; 32] },
}

pub async fn place(workspace: &Workspace, page: &Page) -> Result<()> {
    match page {
        Page::Folder(from) => crate::archive::copied(from, workspace.dir(), FOLDER).map(|_| ()),
        Page::Archive { url, sha256 } => {
            crate::archive::placed(workspace.dir(), FOLDER, url, sha256)
                .await
                .map(|_| ())
        }
    }
}

pub fn served(workspace: &Workspace) -> bool {
    workspace.dir().join(FOLDER).join(PAGE).is_file()
}

pub fn service(dir: &Path) -> ServeDir<ServeFile> {
    let folder = dir.join(FOLDER);
    let page = ServeFile::new(folder.join(PAGE))
        .precompressed_br()
        .precompressed_gzip();
    ServeDir::new(&folder)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(page)
}

pub fn cors() -> tower_http::cors::CorsLayer {
    use tower_http::cors::{Any, CorsLayer};
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
        .allow_private_network(true)
}
