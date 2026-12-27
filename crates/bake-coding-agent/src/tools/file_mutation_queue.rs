//! Serialize local file mutations as Pi's `src/core/tools/file-mutation-queue.ts`
//! does (v1.12.0 `145f6b3a1f9239e82e587ad60a17290227ae1b55`; see the crate's
//! `NOTICE`). All callers share one process-wide registry. Registration
//! resolves a path (canonicalizing the nearest existing ancestor for
//! non-existent paths, and case-folding on Windows; Pi 1.10.0 #13004) before
//! taking its place in the queue, in registration order; unrelated files can
//! execute concurrently.
//!
//! The callback is synchronous. Async callers must run the whole call on an
//! owned blocking worker and await it during teardown. Dropping an async wait
//! must not release a queue while a filesystem operation is still in flight.
//! This module starts no worker and provides no cross-process exclusion.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::session::paths::lexical_normalize;

// The Loom test compiles this same core with instrumented synchronization.
mod sync {
    pub(super) use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
}
mod queue;

/// Run a synchronous mutation after every earlier registration for this file
/// has completed. The callback's return or unwind releases the next waiter.
/// Callback errors propagate unchanged; path-resolution errors run no callback.
///
/// Existing symlink aliases share a queue. A missing path, including `ENOTDIR`,
/// uses its lexical absolute path, as Pi does. Hard links and aliases of missing
/// files need not share a queue. This is ordering, not an authorization check;
/// filesystem changes can invalidate the resolved key after registration.
///
/// Cancellation is cooperative: check it inside the callback before each
/// effect and after completed I/O, as Pi's write and edit tools do. Never
/// launch work that outlives the callback. Recursively entering the same queue
/// from a callback deadlocks; multi-file callbacks must not nest queue calls.
pub fn with_file_mutation_queue<T>(
    file_path: &Path,
    operation: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    static QUEUE: OnceLock<queue::Queue> = OnceLock::new();
    QUEUE
        .get_or_init(queue::Queue::new)
        .run(|| mutation_key(file_path), operation)
}

/// The key of `path`'s queue: its canonicalized realpath when it exists, or
/// its nearest existing ancestor canonicalized with the remaining non-existent
/// suffix reattached (so symlinked parents share one queue key), case-folded
/// on Windows (Pi 1.10.0 #13004).
pub(crate) fn mutation_key(path: &Path) -> io::Result<PathBuf> {
    // path.resolve does not expand '~' or shell paths; the tool owns that step.
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::path::absolute(path)?
    };
    let resolved = lexical_normalize(&absolute);
    match std::fs::canonicalize(&resolved) {
        Ok(canonical) => Ok(normalize_key(canonical)),
        Err(error) if is_missing_path_error(&error) => {
            Ok(normalize_key(canonicalize_nearest_ancestor(&resolved)?))
        }
        Err(error) => Err(error),
    }
}

fn is_missing_path_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn canonicalize_nearest_ancestor(resolved: &Path) -> io::Result<PathBuf> {
    let mut tail = Vec::new();
    let mut current = resolved;
    while let (Some(parent), Some(name)) = (current.parent(), current.file_name()) {
        tail.push(name);
        match std::fs::canonicalize(parent) {
            Ok(mut canonical) => {
                for segment in tail.into_iter().rev() {
                    canonical.push(segment);
                }
                return Ok(canonical);
            }
            Err(error) if is_missing_path_error(&error) => {
                current = parent;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(resolved.to_owned())
}

#[cfg(not(windows))]
fn normalize_key(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn normalize_key(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let normalized = match components.next() {
        Some(Component::Prefix(prefix)) => {
            // canonicalize adds a verbatim prefix, unlike Node realpath. Without this
            // normalization, creating a missing file changes its key mid-operation.
            match prefix.kind() {
                Prefix::VerbatimDisk(drive) => {
                    let mut out = PathBuf::from(format!("{}:", char::from(drive)));
                    out.push(components.as_path());
                    out
                }
                Prefix::VerbatimUNC(server, share) => {
                    let mut prefix = std::ffi::OsString::from(r"\\");
                    prefix.push(server);
                    prefix.push(r"\");
                    prefix.push(share);
                    let mut out = PathBuf::from(prefix);
                    out.push(components.as_path());
                    out
                }
                _ => path,
            }
        }
        _ => path,
    };
    // Pi 1.10.0 #13004: case-fold Windows keys so `a.txt` and `A.txt` share a queue.
    PathBuf::from(normalized.to_string_lossy().to_lowercase())
}

#[cfg(test)]
mod tests;
