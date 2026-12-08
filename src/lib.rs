//! Library root exposing all TileDock modules for both the binary and integration tests.

pub mod types;

// Builder A (`core-data-v3`)
pub mod catalog;
pub mod config;
pub mod icons;
pub mod launcher;

// Builder B (`ui-render-v3`)
pub mod layout;
pub mod render;
pub mod theme;

// Builder C (`media-and-menu`)
pub mod media;
pub mod menu;

// Builder D (`win-host-v3`)
pub mod app;
pub mod desktop_icons;
pub mod tray;
pub mod window;
