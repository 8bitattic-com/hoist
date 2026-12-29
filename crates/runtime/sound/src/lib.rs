//! Sound parts that more than one console's runtime uses: [`Output`], which
//! turns a level that changes in steps into samples, and Sega's [`Psg`].

mod output;
mod psg;

pub use output::{Output, SAMPLE_RATE};
pub use psg::Psg;
