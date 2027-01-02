//! `hoocode app-server`. See `docs/design/app-server.md`.

pub mod items;
pub mod server;
pub mod transport;

pub use hoocode_app_server_protocol::{RunState, Subagent};
pub use server::{
    AppServer, ModelEntry, SavedSession, ScopedInfo, ServerConfig, SessionFactory, SessionHooks,
};
