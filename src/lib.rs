//! Butler — lightweight, crash-safe, event-driven file organizer for Windows.
#![cfg(windows)]

pub mod autostart;
pub mod cli;
pub mod config;
pub mod engine;
pub mod identity;
pub mod instance;
pub mod journal;
pub mod mover;
pub mod preview;
pub mod rescue;
pub mod route;
pub mod tray_model;
pub mod watcher;
