//! Shared core of the pomo timer: session state machine, config, the
//! timewarrior backend, aggregation, and the persisted session state.
//! Used by the `pomo` binary and the `pomo-menubar` companion — sharing
//! `state::StateFile` here is what guarantees the two can never disagree
//! about the file format.

#![expect(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    reason = "published-API polish lints; this library is internal to the \
              workspace and its only consumers are our own two binaries"
)]

pub mod config;
pub mod dates;
pub mod effects;
pub mod export;
pub mod overview;
pub mod state;
pub mod timer;
