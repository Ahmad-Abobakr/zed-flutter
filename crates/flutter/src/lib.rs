//! Native Flutter tooling for Zed.
//!
//! The crate is intentionally self-contained: the core modules are plain Rust
//! (no GPUI dependency) so they can be unit-tested without linking the editor.
//! Enabling the `ui` feature adds the GPUI panels, status-bar item and the
//! small set of registration hooks used by the `zed` crate.

pub mod closing_labels;
pub mod devices;
pub mod devtools;
pub mod diagnostics;
pub mod inspector;
pub mod jsonc;
pub mod launch;
pub mod logs;
mod material_icons_data;
pub mod material_icons;
pub mod process;
pub mod project;
pub mod protocol;
pub mod pub_actions;
pub mod reload;
pub mod session;
pub mod settings;
pub mod sdk;

#[cfg(feature = "ui")]
pub mod ui;

#[cfg(feature = "ui")]
pub use ui::{
    DockPositionSetter, SourceOpener, init, notify_file_saved, register_workspace,
    set_dock_position_setter, set_source_opener,
};
