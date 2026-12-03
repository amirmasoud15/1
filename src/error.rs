//! Unified error type for the whole runtime.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    BadPe(String),
    BadInstruction(String),
    Fault(String),
    Unsupported(String),
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io: {e}"),
            Error::BadPe(s) => write!(f, "bad PE: {s}"),
            Error::BadInstruction(s) => write!(f, "bad instruction: {s}"),
            Error::Fault(s) => write!(f, "fault: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
