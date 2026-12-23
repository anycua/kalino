//! How the Kalino core asks a model, the Rust port of Python's kalino/models: one client per wire format, for servers
//! on this machine and hosted APIs alike, and the ledger that stops paid calls at the sum approved for them.
//!
//! The modules, each using only those above it: a reply's JSON read as Python reads it (values), the proxy a request
//! goes through (proxies), the requests and their connections (api), which server answers at an address (server), a
//! System One endpoint (systemone), what a paid call costs and the ledger (spend), a reply and the errors every client
//! shares (reply), Claude's Messages API (claude), the ChatGPT plan's Responses API over WebSockets and its sign-in
//! (chatgpt), and Chat Completions APIs (chat).

pub mod values;
pub mod proxies;
pub mod api;
pub mod server;
pub mod systemone;
pub mod spend;
pub mod reply;
pub mod claude;
pub mod chatgpt;
pub mod chat;
