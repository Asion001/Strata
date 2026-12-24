//! Strata server library: everything except process start-up lives here so
//! integration tests can build the router directly.

pub mod app_passwords;
pub mod auth;
pub mod background;
pub mod config;
pub mod conflicts;
pub mod connections;
pub mod error;
pub mod favorites;
pub mod files;
pub mod health;
pub mod journal;
pub mod mounts;
pub mod nc;
pub mod openapi;
pub mod previews;
pub mod range;
pub mod routes;
pub mod safe;
pub mod shares;
pub mod snapshots;
pub mod state;
pub mod trash;
pub mod uploads;
pub mod versions;
pub mod vfs;

pub use config::Config;
pub use state::AppState;
