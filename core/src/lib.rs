//! DroidDeck core: pure Rust logic for the emulator manager.
//!
//! Everything here is testable without Windows. Functions that build commands
//! return argument lists; actually spawning processes is kept in small, separate
//! functions so the logic around them can be unit-tested.

pub mod paths;
pub mod prereq;
pub mod sdk;

pub use paths::Paths;
