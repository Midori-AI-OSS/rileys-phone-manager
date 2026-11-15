use std::process::ExitStatus;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, PhoneError>;

#[derive(Debug, Error)]
pub enum PhoneError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("command `{program}` failed ({status}): {stderr}")]
    Command {
        program: String,
        status: String,
        stderr: String,
    },
    #[error("parse error: {0}")]
    Parse(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("device error: {0}")]
    Device(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("scan blocked: {0}")]
    ScanBlocked(String),
    #[error("cancelled")]
    Cancelled,
}

pub fn command_error(program: &str, status: ExitStatus, stderr: &[u8]) -> PhoneError {
    PhoneError::Command {
        program: program.to_owned(),
        status: status.to_string(),
        stderr: String::from_utf8_lossy(stderr).trim().to_owned(),
    }
}
