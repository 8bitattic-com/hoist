//! Taking turns with other `hoist` commands.

use std::fs::{File, TryLockError};
use std::path::Path;

/// Lock the folder at `path`, made if need be, for as long as the result is
/// kept. When another command holds it, `waiting` is called before waiting
/// for it. The system lets go of a lock when its command ends, however it
/// does, and nothing is left in the folder.
pub fn dir(path: &Path, waiting: impl FnOnce()) -> Result<File, String> {
    let err = |e: std::io::Error| format!("locking {}: {e}", path.display());
    std::fs::create_dir_all(path).map_err(err)?;
    let folder = File::open(path).map_err(err)?;
    match folder.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            waiting();
            folder.lock().map_err(err)?;
        }
        Err(TryLockError::Error(e)) => return Err(err(e)),
    }
    Ok(folder)
}
