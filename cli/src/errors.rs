//! How a command ends when it does not go well: the exit code, and what is said.

use std::fmt;

use crate::{
    api::{ApiError, NetworkError},
    ui,
};

pub const ERROR: u8 = 1;
pub const USAGE: u8 = 2;
/// The deployment failed or was cancelled.
pub const DEPLOYED: u8 = 3;

pub type Result<T = (), E = anyhow::Error> = std::result::Result<T, E>;

/// Ends with a code of its own. Without a message nothing more is said: the reason was shown before.
#[derive(Debug)]
pub struct Exit(pub u8, pub String);
/// The command was not used as it has to be.
#[derive(Debug)]
pub struct Usage(pub String);
/// Left with Ctrl+C or Esc.
#[derive(Debug)]
pub struct Cancelled;
/// A choice was needed, and nobody can be asked.
#[derive(Debug)]
pub struct NotInteractive;

macro_rules! error {
    ($($name:ident => $text:expr),+) => {$(
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                let text: fn(&$name) -> String = $text;
                f.write_str(&text(self))
            }
        }
        impl std::error::Error for $name {}
    )+};
}
error!(Exit => |e| e.1.clone(), Usage => |e| e.0.clone(), Cancelled => |_| "cancelled".into(), NotInteractive => |_| "not interactive".into());

pub fn usage(text: impl Into<String>) -> anyhow::Error {
    Usage(text.into()).into()
}

/// Says which flag to pass when there is nobody to ask.
pub fn need_choice<T>(r: Result<T>, flag: &str) -> Result<T> {
    r.map_err(|e| if e.is::<NotInteractive>() { usage(flag) } else { e })
}

/// Shows an error and gives the exit code.
pub fn show(e: &anyhow::Error) -> u8 {
    if e.is::<Cancelled>() {
        ui::info("Cancelled.");
        return ERROR;
    }
    if let Some(Exit(code, text)) = e.downcast_ref() {
        if !text.is_empty() {
            ui::error(text);
        }
        return *code;
    }
    let is_usage = e.is::<Usage>();
    let text = if e.is::<ApiError>() || e.is::<NetworkError>() || is_usage { e.to_string() } else { format!("{e:#}") };
    ui::error(&text);
    if is_usage {
        ui::line(&ui::dim("Run the command with --help for usage."));
        return USAGE;
    }
    ERROR
}
