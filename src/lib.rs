//! Saltnitor library surface (CR-7, REQ-ARCH-002). Integration tests and the acceptance suite
//! import from here; `src/main.rs` only parses flags and calls `startup::run`.
pub mod app;
pub mod auth;
pub mod cli;
pub mod client;
pub mod config;
pub mod config_v1;
pub mod control_api;
pub mod daemon;
pub mod error;
pub mod events;
pub mod gpu;
pub mod hotswap;
pub mod interrogate;
pub mod model;
pub mod proc_keys;
pub mod process;
pub mod proxy;
pub mod proxy_stream;
pub mod runtime;
pub mod service;
pub mod startup;
pub mod storage;
pub mod systemctl;
pub mod telemetry;
pub mod tui;
pub mod ui;
