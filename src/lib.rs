#![forbid(unsafe_code)]

pub mod cli;
pub mod client;
pub mod commands;
pub mod config;
pub mod error;
pub mod mcp_install;
pub mod output;
pub mod terminal;
pub mod types;

/// Installs the default rustls crypto provider once per process.
pub fn init_tls_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
