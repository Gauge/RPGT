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
pub mod fonts;
pub mod game_mode;
pub mod game_store;
pub mod harness;
pub mod http;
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
pub mod text;
pub mod update;
pub mod workdir;

pub use anyhow::Result;

static BUILD_VERSION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Record the full build version string (including the Git revision) from the
/// entry binary so `rpgt-core` does not recompile on every commit.
pub fn set_version(version: &'static str) {
    let _ = BUILD_VERSION.set(version);
}

/// App version, including the Git revision when available.
pub fn version() -> &'static str {
    BUILD_VERSION
        .get()
        .copied()
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
pub(crate) use rpgt_test_support as test_server;

#[cfg(test)]
pub(crate) use rpgt_test_support::gguf as test_gguf;
