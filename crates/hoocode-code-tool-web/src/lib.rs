//! The built-in `WebFetch` and `WebSearch` tools.
//!
//! The reading, converting and searching is webtools (`webtools-fetch`, `webtools-search`), the
//! same code the webtools plugin runs. This crate gives it an HTTP side: [`GatedTransport`],
//! which checks every request hop before it connects. They are off until `enableWeb` is on
//! (`docs/design/plugins.md`, Decisions).

mod args;
mod config;
mod page;
mod tool;
mod transport;

pub use config::SearchConfig;
pub use tool::{create_web_tool_definitions, GateFactory, WebToolOptions, WEB_FETCH, WEB_SEARCH};
pub use transport::{GatedTransport, WebGate};
