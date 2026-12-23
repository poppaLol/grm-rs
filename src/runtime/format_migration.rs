//! The storage format migration runner (ADR 0015, section 4).
//!
//! The runner has exactly one built-in plan, from storage format version 0 to
//! version 1. Version 1 carries the version-0 storage layout over unchanged and
//! adds a header in front of it, so the plan rewrites the same payload with a
//! header naming the migration. The SOML models and the data are carried over
//! untouched.
//!
//! A run has five stages, and holds the workspace's advisory lock throughout, so
//! it refuses to run while an autocommit session has the workspace open:
//!
//! 1. **Preflight.** The checkpoint is format version 0 and loads from the
//!    primary file, not the `.bak` copy. An already-version-1 workspace is
//!    refused here. Nodes, edges and models are counted.
//! 2. **Backup.** The checkpoint, its `.bak` and its `.log` are copied into a new
//!    folder, `<workspace file>.format-backups/<migration id>/`, and synced. The
//!    copy is then loaded and must hold exactly the same data. There is always a
//!    backup, even of an empty workspace. If the backup fails, the run stops and
//!    the workspace files are unchanged.
//! 3. **Apply.** First the ordinary version-0 checkpoint folds the append log
//!    into the checkpoint and clears the log. Then version 1 is written over the
//!    primary and the `.bak`, with no log. A crash at any point leaves a
//!    workspace that opens with the same data: before the version-1 write it is
//!    a version-0 workspace (with or without the old log, which replays
//!    idempotently over the folded checkpoint), and after it a version-1
//!    checkpoint with no log beside it, its `.bak` in version 0 or 1. No crash
//!    state needs the backup restored.
//! 4. **Verify.** The workspace is read again from disk: the primary must be
//!    version 1 with this migration's id, the `.bak` must be too, no log may be
//!    left, and the data must match the preflight exactly.
//! 5. **Record.** `<workspace file>.migrations.jsonl` gets a `started` line
//!    before apply and a final `verified` or `failed` line. A `started` line with
//!    no final line belongs to a run that stopped part way; the next run reports
//!    it.
//!
//! Rollback is restoring the backup folder's files over the workspace, which
//! discards every write made since the migration.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::session::{LoadSource, read_checkpoint_storage_format};
use super::storage_layout::{BUILD_REVISION, RUNTIME_VERSION, StorageFormat};
use super::workspace_lock::WorkspaceLock;
use super::{DurabilityFormat, SessionState};
use crate::fsutil::{
    backup_path, format_backups_path, log_path, migration_log_path, sync_parent_dir,
    write_file_atomically_with_backup,
};
use crate::{GrmError, Result};

/// The name of the built-in plan, recorded in the migration log.
pub const FORMAT_0_TO_1_PLAN: &str = "storage-format-0-to-1";

/// Longest operator name accepted, in bytes.
const MAX_OPERATOR_BYTES: usize = 256;

/// How the operator of a migration was identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorSource {
    /// The authenticated mTLS principal of a secured service request. Recorded
    /// as `mtls-certificate`.
    MtlsCertificate,
    /// A name the operator gave, for example to the offline upgrade command, or
    /// an actor a service client asserted without authentication. Nothing
    /// checked it. Recorded as `claimed`.
    Claimed,
    /// No operator was identified: a service request without an authenticated
    /// principal or asserted actor. Recorded as `unauthenticated`.
    Unauthenticated,
}

impl OperatorSource {
    /// The value recorded in the migration log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MtlsCertificate => "mtls-certificate",
            Self::Claimed => "claimed",
            Self::Unauthenticated => "unauthenticated",
        }
    }
}

/// Who ran a migration, and how that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOperator {
    name: String,
    source: OperatorSource,
    issuer: Option<String>,
}

impl MigrationOperator {
    /// A name the operator gave, which nothing has checked.
    pub fn claimed(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: OperatorSource::Claimed,
            issuer: None,
        }
    }

    /// The principal a service authenticated by its mTLS client certificate.
    /// Only a service that has authenticated the request may use this.
    pub fn mtls_certificate(issuer: impl Into<String>, subject: impl Into<String>) -> Self {
        Self {
            name: subject.into(),
            source: OperatorSource::MtlsCertificate,
            issuer: Some(issuer.into()),
        }
    }

    /// No identified operator.
    pub fn unauthenticated() -> Self {
        Self {
            name: "anonymous".into(),
            source: OperatorSource::Unauthenticated,
            issuer: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> OperatorSource {
        self.source
    }

    /// The issuer of an authenticated principal.
    pub fn issuer(&self) -> Option<&str> {
        self.issuer.as_deref()
    }

    fn validate(&self) -> Result<()> {
        let fields = std::iter::once(&self.name).chain(self.issuer.as_ref());
        for field in fields {
            if field.trim().is_empty()
                || field.len() > MAX_OPERATOR_BYTES
                || field.chars().any(char::is_control)
            {
                return Err(GrmError::Constraint(format!(
                    "the operator must be a non-empty name of at most {MAX_OPERATOR_BYTES} bytes \
                     with no control characters"
                )));
            }
        }
        Ok(())
    }
}

/// Options for creating a local workspace.
///
/// A workspace is created at storage format version 0 unless version 1 is asked
/// for. Creating at version 1 creates the workspace at version 0 and then runs
/// the same recorded 0-to-1 migration as the upgrade command, backup and record
/// included, so it needs an operator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceCreateOptions {
    /// The storage format version to create: 0 (the default) or 1.
    pub format_version: u32,
    /// Who asked for the workspace, recorded by the migration. Required for
    /// version 1.
    pub operator: Option<MigrationOperator>,
}

/// What creating a workspace from a session's content has to do.
pub(crate) enum CreatePlan<'a> {
    /// Write the content in its own format.
    Write,
    /// Write the content in version 0, then run the 0-to-1 migration.
    Upgrade(&'a MigrationOperator),
}

impl WorkspaceCreateOptions {
    /// Version 1, created by `operator`.
    pub fn version_1(operator: MigrationOperator) -> Self {
        Self {
            format_version: 1,
            operator: Some(operator),
        }
    }

    /// Check that an existing workspace, opened instead of created, is in the
    /// format version these options ask for. Opening never changes a format.
    pub fn ensure_matches(&self, existing: &StorageFormat) -> Result<()> {
        if existing.version() == self.format_version {
            return Ok(());
        }
        Err(GrmError::Constraint(format!(
            "the workspace already exists in storage format version {}, not the requested \
             version {}; opening a workspace never changes its format{}",
            existing.version(),
            self.format_version,
            if existing.version() == 0 {
                " (upgrade it with `grm workspace upgrade-format`)"
            } else {
                ""
            }
        )))
    }

    pub(crate) fn plan(&self, content: &StorageFormat) -> Result<CreatePlan<'_>> {
        if self.format_version > 1 {
            return Err(GrmError::Constraint(format!(
                "storage format version {} cannot be created; this runtime creates format \
                 versions 0 and 1",
                self.format_version
            )));
        }
        let content_version = content.version();
        if content_version > self.format_version {
            return Err(GrmError::Constraint(format!(
                "content in storage format version {content_version} cannot be written as a \
                 format version {} workspace",
                self.format_version
            )));
        }
        if content_version == self.format_version {
            return Ok(CreatePlan::Write);
        }
        let operator = self.operator.as_ref().ok_or_else(|| {
            GrmError::Constraint(
                "creating a storage format version 1 workspace runs the recorded 0-to-1 \
                 migration, which needs an operator name"
                    .into(),
            )
        })?;
        operator.validate()?;
        Ok(CreatePlan::Upgrade(operator))
    }
}

/// What a workspace holds, compared before and after a migration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCounts {
    pub nodes: u64,
    pub edges: u64,
    pub node_models: u64,
    pub edge_models: u64,
}

/// The outcome of a storage format migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatMigrationReport {
    /// The migration's id, also named in the version-1 header.
    pub migration_id: String,
    /// The backup folder, relative to the workspace's folder, as recorded.
    pub backup_ref: String,
    /// The backup folder.
    pub backup_dir: PathBuf,
    /// The migration log the run was recorded in.
    pub migration_log: PathBuf,
    /// What the workspace held, before and after.
    pub counts: StorageCounts,
    /// Earlier runs with a `started` line and no final line in the migration log.
    pub interrupted: Vec<String>,
}

/// Where a test run stops, as if the process had died there.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatMigrationStop {
    /// After the version-0 checkpoint has folded and cleared the append log.
    AfterVersion0Checkpoint,
    /// After version 1 has been written, before verify and the final record.
    AfterVersion1Write,
}

/// Move the workspace at `path` from storage format version 0 to version 1,
/// recording `operator` as the person or principal who ran it.
///
/// The workspace must not be open anywhere: the run takes the workspace's
/// advisory lock and is refused if an autocommit session holds it.
pub fn upgrade_storage_format(
    format: DurabilityFormat,
    path: impl AsRef<Path>,
    operator: &MigrationOperator,
) -> Result<FormatMigrationReport> {
    run(format, path.as_ref(), operator, None)
}

/// [`upgrade_storage_format`], stopping at `stop` as if the process had died
/// there. For crash-safety tests only.
#[doc(hidden)]
pub fn upgrade_storage_format_until(
    format: DurabilityFormat,
    path: impl AsRef<Path>,
    operator: &MigrationOperator,
    stop: FormatMigrationStop,
) -> Result<FormatMigrationReport> {
    run(format, path.as_ref(), operator, Some(stop))
}

fn run(
    format: DurabilityFormat,
    path: &Path,
    operator: &MigrationOperator,
    stop: Option<FormatMigrationStop>,
) -> Result<FormatMigrationReport> {
    operator.validate()?;
    let lock = WorkspaceLock::acquire_required(path)?;
    run_locked(format, path, operator, &lock, stop)
}

/// Run the 0-to-1 plan on a workspace whose lock the caller holds.
pub(crate) fn run_locked(
    format: DurabilityFormat,
    path: &Path,
    operator: &MigrationOperator,
    _lock: &WorkspaceLock,
    stop: Option<FormatMigrationStop>,
) -> Result<FormatMigrationReport> {
    operator.validate()?;
    let log = migration_log_path(path);
    let interrupted = interrupted_runs(&log)?;

    // 1. Preflight.
    let (state, payload) = preflight(format, path, &interrupted)?;
    let counts = state.storage_counts();
    let migration_id = new_migration_id();
    let started_at = now();

    // 2. Backup.
    let backup_ref = format!("{}/{migration_id}", file_name(&format_backups_path(path))?);
    let backup_dir = format_backups_path(path).join(&migration_id);
    back_up(format, path, &backup_dir, &payload).map_err(|err| {
        GrmError::FormatMigration(format!(
            "backup failed, so the migration did not run and '{}' is unchanged: {err}",
            path.display()
        ))
    })?;

    // 5. Record: the started line, before anything changes.
    let mut record = MigrationRecord {
        migration_id: migration_id.clone(),
        name: FORMAT_0_TO_1_PLAN.into(),
        kind: "format".into(),
        status: "started".into(),
        from_version: "0".into(),
        to_version: "1".into(),
        operator: operator.name.clone(),
        operator_source: operator.source.as_str().into(),
        operator_issuer: operator.issuer.clone(),
        runtime_version: RUNTIME_VERSION.into(),
        build: BUILD_REVISION.into(),
        backup_ref: backup_ref.clone(),
        counts,
        started_at,
        finished_at: None,
        error: None,
    };
    append_record(&log, &record).map_err(|err| {
        GrmError::FormatMigration(format!(
            "could not record the start of the migration in '{}', so it did not run and '{}' \
             is unchanged (backup in '{backup_ref}'): {err}",
            log.display(),
            path.display()
        ))
    })?;

    let report = FormatMigrationReport {
        migration_id: migration_id.clone(),
        backup_ref,
        backup_dir,
        migration_log: log.clone(),
        counts,
        interrupted,
    };

    // 3. Apply and 4. verify.
    match apply_and_verify(format, path, &state, &payload, &migration_id, stop) {
        Ok(Applied::Stopped) => Ok(report),
        Ok(Applied::Verified) => {
            record.status = "verified".into();
            record.finished_at = Some(now());
            append_record(&log, &record).map_err(|err| {
                GrmError::FormatMigration(format!(
                    "'{}' is now storage format version 1 and verified (migration {migration_id}), \
                     but the final record could not be written to '{}': {err}",
                    path.display(),
                    log.display()
                ))
            })?;
            Ok(report)
        }
        Err(err) => {
            record.status = "failed".into();
            record.finished_at = Some(now());
            record.error = Some(err.to_string());
            // Best effort: the error itself matters more than its record.
            let _ = append_record(&log, &record);
            Err(GrmError::FormatMigration(format!(
                "migration {migration_id} of '{}' failed: {err}. The workspace as it was before \
                 the migration is backed up in '{}'",
                path.display(),
                report.backup_ref
            )))
        }
    }
}

/// Stage 1: the workspace is version 0 and loads from its primary checkpoint.
/// Returns the loaded session and its version-0 payload.
fn preflight(
    format: DurabilityFormat,
    path: &Path,
    interrupted: &[String],
) -> Result<(SessionState, Vec<u8>)> {
    let refused = |reason: String| {
        let earlier = if interrupted.is_empty() {
            String::new()
        } else {
            format!(
                ". The migration log also has runs that started and never finished: {}",
                interrupted.join(", ")
            )
        };
        GrmError::FormatMigration(format!(
            "preflight refused '{}': {reason}{earlier}",
            path.display()
        ))
    };
    if !path.try_exists().unwrap_or(false) {
        return Err(refused(
            "there is no workspace checkpoint at this path".into(),
        ));
    }
    let mut state = SessionState::new();
    let source = state
        .load_workspace_with_source(format, path)
        .map_err(|err| refused(format!("it could not be loaded: {err}")))?;
    if source == LoadSource::Backup {
        return Err(refused(
            "its primary checkpoint is damaged and it only loads from the .bak copy; open it \
             once to repair it, then run the migration again"
                .into(),
        ));
    }
    match state.storage_format() {
        StorageFormat::V0 => {}
        StorageFormat::V1 { migration } => {
            return Err(refused(format!(
                "it is already storage format version 1{}",
                migration
                    .as_ref()
                    .map(|id| format!(" (migration {id})"))
                    .unwrap_or_default()
            )));
        }
    }
    let payload = state.encode_checkpoint(format, &StorageFormat::V0)?;
    Ok((state, payload))
}

/// Stage 2: copy the workspace files into `backup_dir`, sync them, and check
/// that the copy loads with the same data. Reads the workspace, writes nothing
/// in it.
fn back_up(format: DurabilityFormat, path: &Path, backup_dir: &Path, payload: &[u8]) -> Result<()> {
    let io_error = |what: &str, target: &Path, err: io::Error| {
        GrmError::Backend(format!("failed to {what} '{}': {err}", target.display()))
    };
    let root = backup_dir.parent().expect("backup folder has a parent");
    let root_existed = root.is_dir();
    fs::create_dir_all(root).map_err(|err| io_error("create backup folder", root, err))?;
    fs::create_dir(backup_dir).map_err(|err| io_error("create backup folder", backup_dir, err))?;

    let checkpoint_copy = backup_dir.join(file_name(path)?);
    copy_synced(path, &checkpoint_copy).map_err(|err| io_error("back up checkpoint", path, err))?;
    for companion in [backup_path(path), log_path(path)] {
        if companion.try_exists().unwrap_or(true) {
            copy_synced(&companion, &backup_dir.join(file_name(&companion)?))
                .map_err(|err| io_error("back up", &companion, err))?;
        }
    }
    sync_parent_dir(&checkpoint_copy).map_err(|err| io_error("sync", backup_dir, err))?;
    sync_parent_dir(backup_dir).map_err(|err| io_error("sync", root, err))?;
    if !root_existed {
        sync_parent_dir(root).map_err(|err| io_error("sync folder of", root, err))?;
    }

    let mut copy = SessionState::new();
    let source = copy.load_workspace_with_source(format, &checkpoint_copy)?;
    if source != LoadSource::Primary
        || copy.storage_format() != &StorageFormat::V0
        || copy.encode_checkpoint(format, &StorageFormat::V0)? != payload
    {
        return Err(GrmError::Backend(format!(
            "the backup copy in '{}' does not load with the same data as the workspace",
            backup_dir.display()
        )));
    }
    Ok(())
}

fn copy_synced(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    // Write access, because Windows only flushes a file opened for writing.
    OpenOptions::new().write(true).open(to)?.sync_all()
}

enum Applied {
    Verified,
    Stopped,
}

/// Stages 3 and 4. The order is what makes every crash point safe; see the
/// module documentation.
fn apply_and_verify(
    format: DurabilityFormat,
    path: &Path,
    state: &SessionState,
    payload: &[u8],
    migration_id: &str,
    stop: Option<FormatMigrationStop>,
) -> Result<Applied> {
    // Fold the append log into a version-0 checkpoint and clear it, through the
    // ordinary checkpoint path.
    state.save_workspace_in(format, &StorageFormat::V0, path)?;
    if stop == Some(FormatMigrationStop::AfterVersion0Checkpoint) {
        return Ok(Applied::Stopped);
    }

    // Write version 1 over the primary and the .bak. There is no log, so no
    // version-0 record ever sits beside a version-1 checkpoint.
    let log = log_path(path);
    if log.try_exists().unwrap_or(true) {
        return Err(GrmError::Backend(format!(
            "the append log '{}' is still there after the version-0 checkpoint",
            log.display()
        )));
    }
    let version_1 = StorageFormat::V1 {
        migration: Some(migration_id.to_string()),
    };
    let bytes = state.encode_checkpoint(format, &version_1)?;
    write_file_atomically_with_backup(path, &bytes).map_err(|err| {
        GrmError::Backend(format!(
            "failed to write the version-1 checkpoint '{}': {err}",
            path.display()
        ))
    })?;
    if stop == Some(FormatMigrationStop::AfterVersion1Write) {
        return Ok(Applied::Stopped);
    }

    // Verify: read everything back from disk.
    let mut reopened = SessionState::new();
    let source = reopened.load_workspace_with_source(format, path)?;
    if source != LoadSource::Primary || reopened.storage_format() != &version_1 {
        return Err(GrmError::Backend(format!(
            "'{}' did not read back as storage format version 1 of migration {migration_id}",
            path.display()
        )));
    }
    let backup = backup_path(path);
    if read_checkpoint_storage_format(format, &backup)? != version_1 {
        return Err(GrmError::Backend(format!(
            "'{}' did not read back as storage format version 1 of migration {migration_id}",
            backup.display()
        )));
    }
    if log.try_exists().unwrap_or(true) {
        return Err(GrmError::Backend(format!(
            "an append log '{}' appeared during the migration",
            log.display()
        )));
    }
    if reopened.encode_checkpoint(format, &StorageFormat::V0)? != payload {
        return Err(GrmError::Backend(format!(
            "'{}' read back with different data than before the migration",
            path.display()
        )));
    }
    Ok(Applied::Verified)
}

/// One line of the migration log. The fields follow the ADR 0015 `Migration`
/// model, so that the record can move into the workspace once ADR 0015 open
/// question 1 is settled.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MigrationRecord {
    migration_id: String,
    name: String,
    kind: String,
    status: String,
    from_version: String,
    to_version: String,
    operator: String,
    operator_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    operator_issuer: Option<String>,
    runtime_version: String,
    build: String,
    backup_ref: String,
    counts: StorageCounts,
    started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordStatus {
    migration_id: String,
    status: String,
}

/// Append one record to the migration log and sync it.
fn append_record(log: &Path, record: &MigrationRecord) -> io::Result<()> {
    let mut line = serde_json::to_vec(record)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    line.push(b'\n');
    let existed = log.try_exists().unwrap_or(true);
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    file.write_all(&line)?;
    file.sync_all()?;
    if !existed {
        sync_parent_dir(log)?;
    }
    Ok(())
}

/// The ids of runs with a `started` line and no final line. Lines that do not
/// parse, such as a torn last line, are skipped.
fn interrupted_runs(log: &Path) -> Result<Vec<String>> {
    let text = match fs::read_to_string(log) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(GrmError::FormatMigration(format!(
                "failed to read the migration log '{}': {err}",
                log.display()
            )));
        }
    };
    let mut started: Vec<String> = Vec::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<RecordStatus>(line) else {
            continue;
        };
        if record.status == "started" {
            started.push(record.migration_id);
        } else {
            started.retain(|id| *id != record.migration_id);
        }
    }
    Ok(started)
}

fn new_migration_id() -> String {
    format!(
        "{FORMAT_0_TO_1_PLAN}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ")
    )
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn file_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            GrmError::FormatMigration(format!(
                "'{}' has no file name this runtime can use",
                path.display()
            ))
        })
}
