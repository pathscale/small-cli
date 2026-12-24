#![no_std]

extern crate alloc;
extern crate std;

pub mod agent;
pub mod balance;
pub mod config;
pub mod hijack;
pub mod http;
pub mod patch;
pub mod protocol;
pub mod tools;
pub mod trace;

use alloc::string::String;
use core::fmt;

#[derive(Debug)]
pub enum Error {
    Config(String),
    Network(String),
    Provider { status: u16, body: String },
    Json(String),
    Io(String),
    Tool(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "config error: {msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Provider { status, body } => write!(f, "provider HTTP {status}: {body}"),
            Self::Json(msg) => write!(f, "json error: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
            Self::Tool(msg) => write!(f, "tool error: {msg}"),
        }
    }
}

pub type Result<T> = core::result::Result<T, Error>;
