//! What every game module and console runtime share: the [`GameCore`] a
//! runtime implements, the [`Runtime`] that starts it, and the [`GameInfo`]
//! a module describes itself with; code locations ([`Loc`]); the
//! [`files`] the test host, modules and builds pass between them; and the
//! pool runtimes run parallel work on ([`jobs`]).
//!
//! Nothing in this crate knows about a specific console.

pub mod files;
pub mod game;
pub mod jobs;
pub mod loc;

pub use game::{ABI_VERSION, CpuState, GameCore, GameInfo, MediaInfo, Runtime};
pub use loc::{Loc, RAM_SPACE};
