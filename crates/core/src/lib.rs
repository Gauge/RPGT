//! RPGT — RPG Maker MZ/MV translation tool.
//!
//! Pipeline: detect → scan → translate (cached, resumable) → inject → launch.
//!
//! The crate is a library first: the GUI, the CLI and the integration tests
//! all drive this same core, so a string can never be translated differently
//! depending on which door you came in through.

pub mod activity;
pub mod autofix;
pub mod cache;
pub mod characters;
pub mod codes;
pub mod config;
pub mod connections;
pub mod detect;
pub mod diagnostics;
pub mod engine;
pub mod extract;
pub mod flow;
pub mod game_mode;
pub mod game_store;
pub mod harness;
pub mod improve;
pub mod jslex;
mod keychain;
pub mod lang;
pub mod library;
pub mod llm;
pub mod observe;
pub mod pipeline;
pub mod platform;
pub mod provider;
pub mod requirements;
pub mod resources;
pub mod rpgmaker;
pub mod runner;
pub mod runtime;
pub mod scriptcheck;
pub mod sinks;
pub mod telemetry;
pub mod update;
pub mod workdir;

pub use anyhow::Result;

/// App version, including the Git revision when available.
pub const VERSION: &str = env!("RPGT_VERSION");

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../tests/support/mod.rs"]
pub(crate) mod test_server;

#[cfg(test)]
#[path = "../../../tests/support/gguf.rs"]
mod test_gguf;
