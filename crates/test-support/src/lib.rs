//! Shared test helpers for RPGT crates and integration tests.
//!
//! This crate intentionally does not depend on `rpgt-core`, so core's own unit
//! tests can use it as a dev-dependency without compiling a second copy of core.

pub mod env;
pub mod gguf;
pub mod pin;
pub mod serial;
pub mod server;
pub mod test_dir;
pub mod test_home;

pub use server::{Reply, Request, Responder, Script, Server, Step, CHAT, MODEL};
