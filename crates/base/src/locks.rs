//! A lock on a file that one process holds at a time, on every system: flock on a Mac and Linux, LockFileEx on
//! Windows (over the whole file, so it also keeps out a Python Kalino's msvcrt.locking of the first byte). It ends
//! when the file is closed. The same locks as Python's kalino/base/locks.py, on the same files.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Hold the lock of `file`, open for reading or writing (on Windows a file open to append alone cannot be locked; see
/// held); with `wait` false, an error of kind WouldBlock at once when another process holds it.
pub fn hold(file: &File, wait: bool) -> io::Result<()> {
    if wait {
        return file.lock();
    }
    file.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        TryLockError::Error(e) => e,
    })
}

/// The lock of the file at `path`, opened for appending (made when missing), held until the file is dropped. Opened
/// for reading too: Windows' LockFileEx takes only a handle that may read or write, and one that may only append is
/// neither (ERROR_ACCESS_DENIED, os error 5, at every lock).
pub fn held(path: &Path, wait: bool) -> io::Result<File> {
    let file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    hold(&file, wait)?;
    Ok(file)
}
