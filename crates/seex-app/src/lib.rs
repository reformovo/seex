//! Domain state and native reads for the Seex desktop viewer.

#![forbid(unsafe_code)]

pub mod config;
pub mod data;
#[cfg(all(feature = "desktop", target_os = "macos"))]
pub mod desktop;
pub mod domain;
pub mod workbench;

pub use data::SourceError;
