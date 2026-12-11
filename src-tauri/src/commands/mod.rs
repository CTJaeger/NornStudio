//! IPC command modules — every Tauri command exposed to the frontend lives
//! in a dedicated submodule.

pub mod agents;
pub mod app;
pub mod audit;
pub mod chat;
pub mod checkpoints;
pub mod clipboard;
pub mod command_guard;
pub mod context;
pub mod exec;
pub mod file_backups;
pub mod file_tools;
pub mod fs;
pub mod git;
pub mod github;
pub mod history;
pub mod journal;
pub mod keys;
pub mod lifecycle;
pub mod memory;
pub mod rules;
pub mod runner;
pub mod scm;
pub mod search;
pub mod skills;
pub mod subscription;
pub mod tools;
pub mod watch;
pub mod web;
pub mod workflows;
pub mod write_access;
