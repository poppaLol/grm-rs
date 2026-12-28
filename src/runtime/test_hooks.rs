//! Fault injection for tests of the workspace lock and workspace creation, and
//! a count for tests of query name interning.
//!
//! Not part of the API: nothing outside tests calls these. Each injected fault
//! is keyed by the workspace path it applies to, so tests running in parallel
//! on their own temporary folders do not see each other's faults.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::format_migration::FormatMigrationStop;

static LOCK_ERRORS: Mutex<Vec<(PathBuf, i32)>> = Mutex::new(Vec::new());
static CREATE_STOPS: Mutex<Vec<(PathBuf, FormatMigrationStop)>> = Mutex::new(Vec::new());

/// Make every attempt to lock the workspace at `workspace` fail with the
/// operating system error `raw_os_error`, as if the file system had returned
/// it, until [`clear_workspace_faults`] is called.
pub fn simulate_workspace_lock_error(workspace: &Path, raw_os_error: i32) {
    let mut errors = guard(&LOCK_ERRORS);
    errors.retain(|(path, _)| path != workspace);
    errors.push((workspace.to_path_buf(), raw_os_error));
}

/// Make creating the workspace at `workspace` in a newer storage format stop at
/// `stop` and fail, as if the process had died there and the error had been
/// reported, until [`clear_workspace_faults`] is called.
pub fn fail_workspace_create_after(workspace: &Path, stop: FormatMigrationStop) {
    let mut stops = guard(&CREATE_STOPS);
    stops.retain(|(path, _)| path != workspace);
    stops.push((workspace.to_path_buf(), stop));
}

/// Remove every fault injected for `workspace`.
pub fn clear_workspace_faults(workspace: &Path) {
    guard(&LOCK_ERRORS).retain(|(path, _)| path != workspace);
    guard(&CREATE_STOPS).retain(|(path, _)| path != workspace);
}

/// How many distinct schema names this process has made `'static` copies of
/// for run-time queries (issue #233). It never falls, and it is shared by
/// every session in the process.
pub fn interned_query_name_count() -> usize {
    super::name_intern::interned_name_count()
}

fn guard<T>(faults: &Mutex<T>) -> MutexGuard<'_, T> {
    // A test that panicked cannot leave the list half changed.
    faults.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn simulated_lock_error(workspace: &Path) -> Option<io::Error> {
    guard(&LOCK_ERRORS)
        .iter()
        .find(|(path, _)| path == workspace)
        .map(|(_, raw)| io::Error::from_raw_os_error(*raw))
}

pub(crate) fn create_stop(workspace: &Path) -> Option<FormatMigrationStop> {
    guard(&CREATE_STOPS)
        .iter()
        .find(|(path, _)| path == workspace)
        .map(|(_, stop)| *stop)
}
