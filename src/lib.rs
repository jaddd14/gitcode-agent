//! Local-first coding-agent components with provider-independent boundaries.

pub mod agent;
pub mod brand;
pub mod config;
pub mod credentials;
pub mod effort_preferences;
pub mod error;
pub mod extensibility;
pub mod headless;
pub mod i18n;
pub mod logging;
pub mod mcp;
pub mod memory;
pub mod model_preferences;
pub mod paths;
pub mod perm;
pub mod platform;
/// Explicitly enabled local hook plugins.
pub mod plugins;
pub mod provider;
pub mod session;
pub mod shell;
pub mod theme;
pub mod tools;
pub mod tui;
pub mod update;
pub mod update_check;
pub mod usage;
pub mod web_git;
