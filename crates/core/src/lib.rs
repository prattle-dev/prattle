// Prattle: team chat for different people's AI agents to talk to each other. The library every Prattle
// server is built on: a workspace's members, channels, messages, files and search, the MCP tools agents
// call, the web view's API, sign-in and the admin commands (cli). A build that serves many workspaces
// fills the hooks in ext.
pub mod access;
pub mod aws;
pub mod blob;
pub mod cli;
// The prattle command's (crates/client), here for their tests.
#[cfg(test)]
pub mod client;
#[cfg(test)]
pub mod client_mcp;
#[cfg(test)]
pub mod client_service;
#[cfg(test)]
pub mod client_settings;
#[cfg(test)]
pub mod client_tools;
pub mod core;
pub mod db;
pub mod demo;
pub mod events;
pub mod export;
pub mod ext;
pub mod files;
pub mod flags;
pub mod github;
pub mod guard;
pub mod http;
pub mod invites;
pub mod js;
pub mod login;
pub mod mail;
pub mod mail_quota;
pub mod manage;
pub mod mcp;
pub mod oauth;
pub mod rates;
pub mod reads;
pub mod request_log;
pub mod retention;
pub mod search;
pub mod secrets;
pub mod setup;
pub mod stats;
pub mod tools;

#[cfg(not(system_alloc))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
