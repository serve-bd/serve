//! serve-compose.yml: many services of one environment in one file, and how they connect. It
//! is applied from the CLI (`serve compose up`) or the dashboard; Serve never reads it from git.
//!
//! Two kinds of variables: `${{ db.DATABASE_URL }}` is Serve's own link, worked out at each deploy, and a link to
//! another service of the file makes the one wait for the other. `${VAR}` is filled in when the file is applied, from
//! the values that are sent with it.

pub mod apply;
pub mod export;
pub mod file;
pub mod plan;
pub mod run;

pub const FILE: &str = "serve-compose.yml";
