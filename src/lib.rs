//! QPASS audit core. The gate, logs, scope hashes, and resume loop are generic.
//! Rust support and repo-defined commands are plugins.

#![forbid(unsafe_code)]

mod atomic;
mod audit_type;
mod complain;
mod config;
mod engine;
mod gate;
mod improve;
mod init;
mod lock;
mod machine;
mod model;
mod natives;
mod parse;
mod process;
mod router;
mod scope;
mod util;

pub mod cli;
