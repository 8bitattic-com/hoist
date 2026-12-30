//! Sound parts that more than one console's runtime uses: [`Output`], which
//! turns a level that changes in steps into samples, parts of the Game Boy's
//! channels ([`Length`]), which the Game Boy Advance has too, and Sega's [`Psg`].

mod channel;
mod output;
mod psg;

pub use channel::{Length, advance};
pub use output::{Output, SAMPLE_RATE};
pub use psg::Psg;
