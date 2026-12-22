//! Arivien Vision alert engine: absence, restricted-zone and tray-check rules
//! on top of Frigate, driving a signal tower and phone notifications.

pub mod app;
pub mod config;
pub mod engine;
pub mod logger;
pub mod mqtt;
pub mod notify;
pub mod outputs;
pub mod rules;
pub mod store;
pub mod web;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
