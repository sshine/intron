//! Domain types shared by every intron process.
//!
//! This crate deliberately has no UI, provider or Scheme dependency. It is the
//! contract hub: sessions, projects, messages, events, tools and the traits that
//! connect them.

pub mod agent;
pub mod auth;
pub mod config;
pub mod error;
pub mod event;
pub mod hooks;
pub mod jsonl;
pub mod message;
pub mod palette;
pub mod plugin;
pub mod project;
pub mod prompt;
pub mod provider;
pub mod recap;
pub mod secrets;
pub mod selection;
pub mod session;
pub mod session_index;
pub mod settings;
pub mod skill;
pub mod subagent;
pub mod table;
pub mod tags;
pub mod tool;
pub mod util;

pub use error::{Error, Result};
