#![forbid(unsafe_code)]

//! Updates a Docker Compose application, and brings back the old version with
//! its data when the new one fails.
//!
//! [`update`] is the way forward and [`back`] the way back. [`change`] has the
//! steps they share, [`state`] the journal that lets any run finish what
//! another one began, and [`helper`] the container that copies. Only [`talk`]
//! prints.

#[cfg(not(unix))]
compile_error!("volumeback supports Linux and macOS");

pub mod app;
pub mod back;
pub mod change;
pub mod choice;
pub mod clean;
pub mod cli;
pub mod compose;
pub mod docker;
pub mod health;
pub mod helper;
pub mod list;
pub mod previous;
pub mod problem;
pub mod signals;
pub mod state;
pub mod talk;
pub mod text;
pub mod trial;
pub mod update;
