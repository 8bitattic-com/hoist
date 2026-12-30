//! The PlayStation's part of the build. The runtime modules embed is
//! `hoist-ps1`.
//!
//! - [`disc`]: reading a disc image (a cue sheet and its files) and what is on it.
//! - [`discovery`]: finding code in the BIOS and in snapshots of RAM.
//! - [`codegen`]: writing it as Rust, RAM code page by page.
//! - [`libcrypt`]: which discs have that copy protection, and reading `.sbi` files.
//! - [`toolchain`]: the console's [`hoist_toolchain::Console`].

pub mod codegen;
pub mod disc;
pub mod discovery;
pub mod libcrypt;
pub mod toolchain;

pub use toolchain::Ps1Console;
