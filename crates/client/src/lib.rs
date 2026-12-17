//! rdesk client: connection manager, viewer window and headless mode.

pub mod agents;
pub mod app;
pub mod audio;
pub mod extend;
pub mod gpu;
pub mod headless;
pub mod input_only;
pub mod keys;
pub mod terminal;

pub use rdesk_core::{conn, secrets, tunnel};
pub mod ui;
pub mod viewer;
