//! RPGT's desktop workbench.

#![deny(clippy::disallowed_methods)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "Tests drive and inspect worker completion"
    )
)]
pub mod gui;

#[cfg(test)]
use rpgt_test_support::gguf as test_gguf;

use rpgt_core::*;

#[cfg(test)]
use rpgt_test_support::test_home;

#[cfg(test)]
use rpgt_test_support::test_dir;
