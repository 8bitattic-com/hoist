//! What every game module and console runtime share: the [`GameCore`] a
//! runtime implements, the [`Runtime`] that starts it, and the [`GameInfo`]
//! a module describes itself with; what is plugged into its ports
//! ([`Plugs`]); the shape of its picture on a television ([`Tv`]); code locations ([`Loc`]); the [`files`] the test host, modules and builds pass between them; drawing
//! on the host's GPU ([`gpu`]); what a module's interpreter ran for want of
//! compiled code ([`misses`]), with the pages of RAM code it keeps for builds
//! ([`pages`]), and how that is
//! checked before compiled code runs, on consoles with little RAM
//! ([`routine`]) and with more ([`ram_code`]); and the pool runtimes run
//! parallel work on ([`jobs`]).
//!
//! Nothing in this crate knows about a specific console.

pub mod files;
pub mod game;
pub mod gpu;
pub mod jobs;
pub mod loc;
pub mod misses;
pub mod pages;
pub mod plugs;
pub mod ram_code;
pub mod routine;
pub mod tv;

pub use game::{
    ABI_VERSION, CpuState, GameCore, GameInfo, MediaInfo, Memory, Runtime, VERSION, check_save,
    differences, to_bytes,
};
pub use loc::{Loc, RAM_SPACE};
pub use misses::{Misses, Pages};
pub use plugs::Plugs;
pub use tv::Tv;
