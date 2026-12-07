//! IPC command modules.
//!
//! Every Tauri command exposed to the frontend lives in a dedicated submodule
//! (global rule: "Keep Tauri IPC commands modular"). Each submodule documents
//! its own input-validation and failure behaviour.

pub mod app;
pub mod chat;
pub mod context;
pub mod fs;
pub mod keys;
pub mod rules;
pub mod subscription;
pub mod tools;
