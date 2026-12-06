//! DroidDeck core: pure Rust logic for the emulator manager.
//!
//! Everything here is testable without Windows. Functions that build commands
//! return argument lists; actually spawning processes is kept in small, separate
//! functions so the logic around them can be unit-tested.

pub mod adb;
pub mod engine;
pub mod error;
pub mod instances;
pub mod manager;
pub mod paths;
pub mod prereq;
pub mod root;
pub mod scrcpy;
pub mod yuv;
pub mod sdk;

pub use error::{Error, Result};
pub use manager::Manager;
pub use paths::Paths;
