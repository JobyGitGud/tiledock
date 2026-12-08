//! Library root exposing all modules for both the binary and integration tests.

pub mod types;

// Builder 1 (`core-data`)
pub mod catalog;
pub mod config;
pub mod icons;
pub mod launcher;

// Builder 2 (`ui-render`)
pub mod layout;
pub mod render;
pub mod theme;

// Builder 3 (`win-host`)
pub mod app;
pub mod desktop_icons;
pub mod tray;
pub mod window;
