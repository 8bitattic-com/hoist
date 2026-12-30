//! What a runtime records of the code its interpreter runs for want of
//! compiled code, for the next build to compile.

use crate::files::CodePage;
use crate::loc::{Loc, LocHash};
use std::collections::HashSet;

/// The instructions a game's interpreter ran because the compiled code did
/// not have them, since the module started.
#[derive(Default)]
pub struct Misses<L: ?Sized> {
    /// Where each was.
    pub ran: HashSet<Loc, LocHash>,
    /// The pages of RAM they ran from, as they were then.
    pub log: L,
}

/// A log of pages of RAM code ran from: [`crate::pages::PageLog`], or
/// [`crate::ram_code::PageLog`] on a console with more RAM.
pub trait Pages {
    fn pages(&self) -> &[CodePage];
    /// Pages kept and instructions noted so far: a cheap sign of change.
    fn changes(&self) -> u64;
}

impl<L> Misses<L> {
    pub fn new(log: L) -> Self {
        Misses {
            ran: HashSet::default(),
            log,
        }
    }
}

impl<L: Pages + ?Sized> Misses<L> {
    /// Where the instructions were, sorted.
    pub fn locations(&self) -> Vec<Loc> {
        let mut v: Vec<Loc> = self.ran.iter().copied().collect();
        v.sort_unstable();
        v
    }

    /// The pages of RAM they ran from.
    pub fn pages(&self) -> &[CodePage] {
        self.log.pages()
    }

    /// A number that changes whenever there is more to report.
    pub fn version(&self) -> u64 {
        self.ran.len() as u64 + self.log.changes()
    }
}
