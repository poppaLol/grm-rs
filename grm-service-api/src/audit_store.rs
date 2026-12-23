use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::{
    SECURITY_AUDIT_MAX_EVENT_BYTES, SECURITY_AUDIT_SCHEMA_VERSION, SecurityAuditEvent,
    SecurityAuditSink, SecurityAuditSinkError, SecurityAuditSinkHealth, security_audit_event_size,
};

const METADATA_VERSION: u16 = 1;
const RECORD_VERSION: u16 = 1;
const AUDIT_DIR: &str = "audit";
const METADATA_FILE: &str = "store-metadata";
const LOG_FILE: &str = "security-audit.log";
const COMPACTION_FILE: &str = "security-audit.log.compacting";
const COUNTER_RESERVATION_RANGE: u64 = 64;
/// Largest log the store accepts, whatever the configured retention. A log written
/// under a higher limit must still open after an operator lowers the limit.
const MAX_LOG_BYTES: usize = 1024 * 1024 * 1024;
/// How long past `max_age` an expired record may stay before it is trimmed, so a
/// steady flow of requests does not rewrite the log for each expiring record.
const MAX_AGE_TRIM_DELAY: Duration = Duration::from_secs(60 * 60);

/// How much audit history the durable store keeps. The log is trimmed when any limit
/// is exceeded. Going over the count or byte limit removes the oldest quarter, so the
/// log is rewritten once for many records instead of once for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecurityAuditRetention {
    pub max_events: usize,
    pub max_bytes: usize,
    pub max_age: Duration,
}

impl Default for SecurityAuditRetention {
    /// About 7,000 ordinary requests, which write seven records each.
    fn default() -> Self {
        Self {
            max_events: 50_000,
            max_bytes: 64 * 1024 * 1024,
            max_age: Duration::from_secs(30 * 24 * 60 * 60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditStoreFailurePoint {
    ServiceRootSync,
    InitialMetadataWrite,
    InitialMetadataSync,
    MetadataTempWrite,
    MetadataTempSync,
    MetadataRename,
    MetadataDirectorySync,
    AuditLogWrite,
    AuditLogSync,
    FirstAuditDirectorySync,
    CompactionWrite,
    CompactionSync,
    CompactionRename,
    CompactionDirectorySync,
    RecoveryDirectorySync,
    RecoveryLogSync,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditStoreIoStats {
    pub metadata_replacements: u64,
    pub metadata_file_syncs: u64,
    pub metadata_directory_syncs: u64,
    pub audit_log_writes: u64,
    pub audit_log_syncs: u64,
    pub compactions: u64,
}

#[derive(Debug, Default)]
struct AuditStoreInstrumentationState {
    fail_next: Option<AuditStoreFailurePoint>,
    stats: AuditStoreIoStats,
}

#[derive(Debug, Clone, Default)]
pub struct AuditStoreInstrumentation(Arc<Mutex<AuditStoreInstrumentationState>>);

impl AuditStoreInstrumentation {
    pub fn fail_next(&self, point: AuditStoreFailurePoint) {
        if let Ok(mut state) = self.0.lock() {
            state.fail_next = Some(point);
        }
    }

    pub fn stats(&self) -> AuditStoreIoStats {
        self.0.lock().map(|state| state.stats).unwrap_or_default()
    }

    fn check(&self, point: AuditStoreFailurePoint) -> io::Result<()> {
        let mut state = self
            .0
            .lock()
            .map_err(|_| io::Error::other("audit instrumentation unavailable"))?;
        if state.fail_next == Some(point) {
            state.fail_next = None;
            return Err(io::Error::other("injected audit store failure"));
        }
        Ok(())
    }

    fn update(&self, update: impl FnOnce(&mut AuditStoreIoStats)) {
        if let Ok(mut state) = self.0.lock() {
            update(&mut state.stats);
        }
    }
}

#[derive(Debug)]
struct AuditStoreOwnership {
    path: PathBuf,
}

impl Drop for AuditStoreOwnership {
    fn drop(&mut self) {
        if let Ok(mut paths) = open_audit_stores().lock() {
            paths.remove(&self.path);
        }
    }
}

fn open_audit_stores() -> &'static Mutex<BTreeSet<PathBuf>> {
    static OPEN: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    OPEN.get_or_init(|| Mutex::new(BTreeSet::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityAuditStoreOpenState {
    Initialized,
    Reopened,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityAuditStoreRecovery {
    pub open_state: SecurityAuditStoreOpenState,
    pub store_generation_id: String,
    pub retained_records: usize,
    pub ignored_torn_final_record: bool,
    /// Records that the log holds after a record with a higher event id. They are
    /// retained in event id order, and the log is written in that order when it is
    /// next compacted.
    pub out_of_order_records: usize,
    pub next_event_id: u64,
    pub next_request_id: u64,
    pub next_service_sequence: u64,
    pub future_dated_records: usize,
}

#[derive(Debug)]
pub enum SecurityAuditStoreOpenError {
    Unavailable,
    MalformedMetadata,
    UnsupportedMetadataVersion,
    MalformedRecord,
    UnsupportedRecordVersion,
    InconsistentStore,
    CounterExhausted,
    InvalidRetention,
    AlreadyOpen,
}

impl fmt::Display for SecurityAuditStoreOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "audit store unavailable",
            Self::MalformedMetadata => "audit store metadata is malformed",
            Self::UnsupportedMetadataVersion => "audit store metadata version is unsupported",
            Self::MalformedRecord => "audit store contains a malformed complete record",
            Self::UnsupportedRecordVersion => "audit store record version is unsupported",
            Self::InconsistentStore => "audit store metadata and records are inconsistent",
            Self::CounterExhausted => "audit store identifier space is exhausted",
            Self::InvalidRetention => "audit store retention configuration is invalid",
            Self::AlreadyOpen => "audit store is already open in this process",
        })
    }
}

impl std::error::Error for SecurityAuditStoreOpenError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoreMetadata {
    version: u16,
    store_generation_id: String,
    // Reserved high-water marks are synchronized before identifiers are issued.
    // A crash can leave gaps, but a restart never reuses an issued identifier.
    reserved_event_id: u64,
    reserved_request_id: u64,
    reserved_service_sequence: u64,
    // Accepted high-water marks describe only records accepted in the log.
    accepted_event_id: u64,
    accepted_request_id: u64,
    accepted_service_sequence: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAuditRecord {
    version: u16,
    store_generation_id: String,
    event: SecurityAuditEvent,
}

#[derive(Debug)]
struct StoreState {
    metadata: StoreMetadata,
    events: VecDeque<SecurityAuditEvent>,
    record_bytes: VecDeque<usize>,
    retained_bytes: usize,
    degraded: bool,
    // Records are in the log but have not been synced to disk yet.
    unsynced: bool,
    // A log write or sync failed. Nothing more is accepted until recovery has re-read
    // the log, so a new record can never follow a partial one.
    needs_recovery: bool,
    // After a failed sync the system may report a later sync of the same file as
    // successful without having written the data. Recovery then writes a new file.
    rewrite_on_recovery: bool,
    next_event_id: u64,
    next_request_id: u64,
    next_service_sequence: u64,
    future_dated_records: usize,
}

impl StoreState {
    /// Every record written so far is on disk.
    fn mark_synced(&mut self) {
        self.unsynced = false;
        if let Some(last) = self.events.back() {
            let metadata = &mut self.metadata;
            metadata.accepted_event_id = metadata.accepted_event_id.max(last.event_id);
            metadata.accepted_request_id = metadata.accepted_request_id.max(last.request_id);
            metadata.accepted_service_sequence = metadata
                .accepted_service_sequence
                .max(last.service_sequence);
        }
    }

    fn fail(&mut self) -> SecurityAuditSinkError {
        self.degraded = true;
        self.needs_recovery = true;
        SecurityAuditSinkError::Unavailable
    }
}

#[derive(Debug, Clone)]
pub struct DurableSecurityAuditStore {
    audit_dir: PathBuf,
    metadata_path: PathBuf,
    log_path: PathBuf,
    max_events: usize,
    max_bytes: usize,
    max_age: Duration,
    state: Arc<Mutex<StoreState>>,
    recovery: SecurityAuditStoreRecovery,
    instrumentation: AuditStoreInstrumentation,
    _ownership: Arc<AuditStoreOwnership>,
}

impl DurableSecurityAuditStore {
    pub fn open_default(
        service_root: impl AsRef<Path>,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        Self::open_with_retention(service_root, SecurityAuditRetention::default())
    }

    pub fn open_with_retention(
        service_root: impl AsRef<Path>,
        retention: SecurityAuditRetention,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        Self::open(
            service_root,
            retention.max_events,
            retention.max_bytes,
            retention.max_age,
        )
    }

    pub fn open(
        service_root: impl AsRef<Path>,
        max_events: usize,
        max_bytes: usize,
        max_age: Duration,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        Self::open_with_instrumentation(
            service_root,
            max_events,
            max_bytes,
            max_age,
            AuditStoreInstrumentation::default(),
        )
    }

    pub fn open_with_instrumentation(
        service_root: impl AsRef<Path>,
        max_events: usize,
        max_bytes: usize,
        max_age: Duration,
        instrumentation: AuditStoreInstrumentation,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        if max_events == 0 || max_bytes == 0 || max_bytes > MAX_LOG_BYTES || max_age.is_zero() {
            return Err(SecurityAuditStoreOpenError::InvalidRetention);
        }
        let service_root = service_root.as_ref().to_path_buf();
        let audit_dir = service_root.join(AUDIT_DIR);
        let metadata_path = audit_dir.join(METADATA_FILE);
        let log_path = audit_dir.join(LOG_FILE);
        let audit_dir_existed = audit_dir.exists();
        create_private_dir(&service_root)?;
        create_private_dir(&audit_dir)?;
        let ownership_path = audit_dir
            .canonicalize()
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
        {
            let mut paths = open_audit_stores()
                .lock()
                .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            if !paths.insert(ownership_path.clone()) {
                return Err(SecurityAuditStoreOpenError::AlreadyOpen);
            }
        }
        let ownership = Arc::new(AuditStoreOwnership {
            path: ownership_path,
        });
        if !audit_dir_existed {
            instrumentation
                .check(AuditStoreFailurePoint::ServiceRootSync)
                .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            sync_dir(&service_root).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
        }
        let (metadata, open_state) = if metadata_path.exists() {
            (
                read_metadata(&metadata_path)?,
                SecurityAuditStoreOpenState::Reopened,
            )
        } else {
            let metadata = StoreMetadata {
                version: METADATA_VERSION,
                store_generation_id: random_generation_id()?,
                reserved_event_id: 0,
                reserved_request_id: 0,
                reserved_service_sequence: 0,
                accepted_event_id: 0,
                accepted_request_id: 0,
                accepted_service_sequence: 0,
            };
            write_new_metadata(&metadata_path, &metadata, &instrumentation)?;
            instrumentation
                .check(AuditStoreFailurePoint::MetadataDirectorySync)
                .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            sync_dir(&audit_dir).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            (metadata, SecurityAuditStoreOpenState::Initialized)
        };
        if metadata.version != METADATA_VERSION {
            return Err(SecurityAuditStoreOpenError::UnsupportedMetadataVersion);
        }
        if metadata.store_generation_id.len() != 32
            || !metadata
                .store_generation_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(SecurityAuditStoreOpenError::MalformedMetadata);
        }
        let (records, ignored_torn_final_record) = read_records(&log_path, &metadata)?;
        let RecoveredRecords {
            events,
            record_bytes,
            retained_bytes,
            future_dated_records,
            out_of_order_records,
            ..
        } = recover_records(records, &metadata, max_bytes)?;
        let recovered_record_count = events.len();
        let recovered_retained_bytes = retained_bytes;
        for value in [
            metadata.reserved_event_id,
            metadata.reserved_request_id,
            metadata.reserved_service_sequence,
        ] {
            value
                .checked_add(1)
                .ok_or(SecurityAuditStoreOpenError::CounterExhausted)?;
        }
        let next_event_id = metadata.reserved_event_id.saturating_add(1);
        let next_request_id = metadata.reserved_request_id.saturating_add(1);
        let next_service_sequence = metadata.reserved_service_sequence.saturating_add(1);
        let mut state = StoreState {
            metadata,
            events,
            record_bytes,
            retained_bytes,
            degraded: false,
            unsynced: false,
            needs_recovery: false,
            rewrite_on_recovery: false,
            next_event_id,
            next_request_id,
            next_service_sequence,
            future_dated_records,
        };
        prune_retention(
            &mut state,
            max_events,
            max_bytes,
            max_age,
            SystemTime::now(),
        );
        let recovery_requires_compaction = ignored_torn_final_record
            || recovered_record_count != state.events.len()
            || recovered_retained_bytes != state.retained_bytes;
        let recovery = SecurityAuditStoreRecovery {
            open_state,
            store_generation_id: state.metadata.store_generation_id.clone(),
            retained_records: state.events.len(),
            ignored_torn_final_record,
            out_of_order_records,
            next_event_id: state.metadata.reserved_event_id + 1,
            next_request_id: state.metadata.reserved_request_id + 1,
            next_service_sequence: state.metadata.reserved_service_sequence + 1,
            future_dated_records,
        };
        let store = Self {
            audit_dir,
            metadata_path,
            log_path,
            max_events,
            max_bytes,
            max_age,
            state: Arc::new(Mutex::new(state)),
            recovery,
            instrumentation,
            _ownership: ownership,
        };
        // Remove an uncommitted compaction artifact. The active log remains authoritative.
        let _ = fs::remove_file(store.audit_dir.join(COMPACTION_FILE));
        if recovery_requires_compaction {
            store.compact_if_pruned()?;
        }
        Ok(store)
    }

    pub fn recovery(&self) -> &SecurityAuditStoreRecovery {
        &self.recovery
    }

    pub fn store_generation_id(&self) -> &str {
        &self.recovery.store_generation_id
    }

    pub fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        <Self as SecurityAuditSink>::retained_events(self)
    }

    pub fn future_dated_records(&self) -> usize {
        <Self as SecurityAuditSink>::future_dated_records(self)
    }

    pub fn audit_directory(&self) -> &Path {
        &self.audit_dir
    }

    fn lock(&self) -> Result<MutexGuard<'_, StoreState>, SecurityAuditSinkError> {
        self.state
            .lock()
            .map_err(|_| SecurityAuditSinkError::Unavailable)
    }

    /// Write one complete record to the log without waiting for the disk.
    fn write(
        &self,
        state: &mut StoreState,
        event: SecurityAuditEvent,
    ) -> Result<(), SecurityAuditSinkError> {
        if state.needs_recovery {
            return Err(SecurityAuditSinkError::Unavailable);
        }
        validate_event_for_append(&event).map_err(|_| SecurityAuditSinkError::EventTooLarge)?;
        let record = PersistedAuditRecord {
            version: RECORD_VERSION,
            store_generation_id: state.metadata.store_generation_id.clone(),
            event,
        };
        let mut line =
            serde_json::to_vec(&record).map_err(|_| SecurityAuditSinkError::Unavailable)?;
        line.push(b'\n');
        if line.len() > SECURITY_AUDIT_MAX_EVENT_BYTES || line.len() > self.max_bytes {
            return Err(SecurityAuditSinkError::EventTooLarge);
        }
        if record.event.event_id > state.metadata.reserved_event_id
            || record.event.request_id > state.metadata.reserved_request_id
            || record.event.service_sequence > state.metadata.reserved_service_sequence
        {
            state.degraded = true;
            return Err(SecurityAuditSinkError::Unavailable);
        }
        let log_existed = self.log_path.exists();
        if append_to_log(&self.log_path, &line, &self.instrumentation).is_err()
            || (!log_existed
                && (self
                    .instrumentation
                    .check(AuditStoreFailurePoint::FirstAuditDirectorySync)
                    .is_err()
                    || sync_dir(&self.audit_dir).is_err()))
        {
            return Err(state.fail());
        }
        state.unsynced = true;
        state.retained_bytes += line.len();
        state.record_bytes.push_back(line.len());
        state.events.push_back(record.event);
        if trim_retention(
            state,
            self.max_events,
            self.max_bytes,
            self.max_age,
            SystemTime::now(),
        ) {
            if compact(
                &self.audit_dir,
                &self.log_path,
                &state.metadata,
                &state.events,
                &self.instrumentation,
            )
            .is_err()
            {
                return Err(state.fail());
            }
            state.mark_synced();
        }
        Ok(())
    }

    /// Wait until every record written so far is on disk.
    fn sync_log(&self, state: &mut StoreState) -> Result<(), SecurityAuditSinkError> {
        if state.needs_recovery {
            return Err(SecurityAuditSinkError::Unavailable);
        }
        if state.unsynced {
            if sync_log_file(&self.log_path, &self.instrumentation).is_err() {
                state.rewrite_on_recovery = true;
                return Err(state.fail());
            }
            state.mark_synced();
        }
        state.degraded = false;
        Ok(())
    }

    /// Issue the next event id and service sequence, reserving a new range first when
    /// the current one is used up.
    fn next_event_identity(
        &self,
        state: &mut StoreState,
    ) -> Result<(u64, u64), SecurityAuditSinkError> {
        if state.next_event_id > state.metadata.reserved_event_id
            || state.next_service_sequence > state.metadata.reserved_service_sequence
        {
            let previous_event_reserved = state.metadata.reserved_event_id;
            let previous_sequence_reserved = state.metadata.reserved_service_sequence;
            state.metadata.reserved_event_id = state
                .metadata
                .reserved_event_id
                .checked_add(COUNTER_RESERVATION_RANGE)
                .ok_or(SecurityAuditSinkError::Unavailable)?;
            state.metadata.reserved_service_sequence = state
                .metadata
                .reserved_service_sequence
                .checked_add(COUNTER_RESERVATION_RANGE)
                .ok_or(SecurityAuditSinkError::Unavailable)?;
            if replace_metadata(
                &self.metadata_path,
                &self.audit_dir,
                &state.metadata,
                &self.instrumentation,
            )
            .is_err()
            {
                state.metadata.reserved_event_id = previous_event_reserved;
                state.metadata.reserved_service_sequence = previous_sequence_reserved;
                state.degraded = true;
                return Err(SecurityAuditSinkError::Unavailable);
            }
        }
        let event_id = state.next_event_id;
        let sequence = state.next_service_sequence;
        state.next_event_id = event_id
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        state.next_service_sequence = sequence
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        Ok((event_id, sequence))
    }

    fn compact_if_pruned(&self) -> Result<(), SecurityAuditStoreOpenError> {
        let state = self
            .state
            .lock()
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
        if state.events.len() == state.record_bytes.len() {
            compact(
                &self.audit_dir,
                &self.log_path,
                &state.metadata,
                &state.events,
                &self.instrumentation,
            )?;
        }
        Ok(())
    }
}

impl SecurityAuditSink for DurableSecurityAuditStore {
    fn allocate_request_id(&self) -> Result<u64, SecurityAuditSinkError> {
        // A request starts here, so this is where a store that failed for an earlier
        // request gets its chance to recover.
        if self.lock()?.needs_recovery {
            self.try_recover()?;
        }
        let mut state = self.lock()?;
        if state.next_request_id > state.metadata.reserved_request_id {
            let previous_reserved = state.metadata.reserved_request_id;
            state.metadata.reserved_request_id = state
                .metadata
                .reserved_request_id
                .checked_add(COUNTER_RESERVATION_RANGE)
                .ok_or(SecurityAuditSinkError::Unavailable)?;
            if replace_metadata(
                &self.metadata_path,
                &self.audit_dir,
                &state.metadata,
                &self.instrumentation,
            )
            .is_err()
            {
                state.metadata.reserved_request_id = previous_reserved;
                state.degraded = true;
                return Err(SecurityAuditSinkError::Unavailable);
            }
        }
        let id = state.next_request_id;
        state.next_request_id = id
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        Ok(id)
    }

    fn allocate_event_identity(&self) -> Result<(u64, u64), SecurityAuditSinkError> {
        self.next_event_identity(&mut *self.lock()?)
    }

    /// Takes the identity and writes the record under one hold of the store lock, so
    /// the log holds records in event id order however many requests write at once.
    fn append_with_next_identity(
        &self,
        mut event: SecurityAuditEvent,
        durable: bool,
    ) -> Result<(), SecurityAuditSinkError> {
        let mut state = self.lock()?;
        let (event_id, service_sequence) = self.next_event_identity(&mut state)?;
        event.event_id = event_id;
        event.service_sequence = service_sequence;
        self.write(&mut state, event)?;
        if durable {
            self.sync_log(&mut state)?;
        }
        Ok(())
    }

    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        let mut state = self.lock()?;
        self.write(&mut state, event)?;
        self.sync_log(&mut state)
    }

    fn append_unsynced(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        self.write(&mut *self.lock()?, event)
    }

    fn sync(&self) -> Result<(), SecurityAuditSinkError> {
        self.sync_log(&mut *self.lock()?)
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        self.state
            .lock()
            .map(|state| {
                if state.degraded {
                    SecurityAuditSinkHealth::Degraded
                } else {
                    SecurityAuditSinkHealth::Healthy
                }
            })
            .unwrap_or(SecurityAuditSinkHealth::Degraded)
    }

    fn try_recover(&self) -> Result<SecurityAuditSinkHealth, SecurityAuditSinkError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SecurityAuditSinkError::Unavailable)?;
        let recovered = (|| -> Result<StoreState, SecurityAuditStoreOpenError> {
            let metadata = read_metadata(&self.metadata_path)?;
            if metadata.version != METADATA_VERSION
                || metadata.store_generation_id != state.metadata.store_generation_id
                || metadata.store_generation_id.len() != 32
                || !metadata
                    .store_generation_id
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
                || metadata.accepted_event_id > metadata.reserved_event_id
                || metadata.accepted_request_id > metadata.reserved_request_id
                || metadata.accepted_service_sequence > metadata.reserved_service_sequence
            {
                return Err(SecurityAuditStoreOpenError::InconsistentStore);
            }
            let next_reserved_event = metadata
                .reserved_event_id
                .checked_add(1)
                .ok_or(SecurityAuditStoreOpenError::CounterExhausted)?;
            let next_reserved_request = metadata
                .reserved_request_id
                .checked_add(1)
                .ok_or(SecurityAuditStoreOpenError::CounterExhausted)?;
            let next_reserved_sequence = metadata
                .reserved_service_sequence
                .checked_add(1)
                .ok_or(SecurityAuditStoreOpenError::CounterExhausted)?;
            let (records, torn) = read_records(&self.log_path, &metadata)?;
            let recovered_count = records.len();
            let RecoveredRecords {
                events,
                record_bytes,
                retained_bytes,
                maximum_event,
                maximum_request,
                maximum_sequence,
                future_dated_records,
                ..
            } = recover_records(records, &metadata, self.max_bytes)?;
            let recovered_bytes = retained_bytes;
            let mut candidate = StoreState {
                metadata,
                events,
                record_bytes,
                retained_bytes,
                degraded: true,
                unsynced: false,
                needs_recovery: false,
                rewrite_on_recovery: false,
                next_event_id: state.next_event_id.max(next_reserved_event),
                next_request_id: state.next_request_id.max(next_reserved_request),
                next_service_sequence: state.next_service_sequence.max(next_reserved_sequence),
                future_dated_records,
            };
            prune_retention(
                &mut candidate,
                self.max_events,
                self.max_bytes,
                self.max_age,
                SystemTime::now(),
            );
            let compacted = torn
                || state.rewrite_on_recovery
                || recovered_count != candidate.events.len()
                || recovered_bytes != candidate.retained_bytes;
            if compacted {
                compact(
                    &self.audit_dir,
                    &self.log_path,
                    &candidate.metadata,
                    &candidate.events,
                    &self.instrumentation,
                )?;
            } else {
                match File::open(&self.log_path) {
                    Ok(file) => {
                        self.instrumentation
                            .check(AuditStoreFailurePoint::RecoveryLogSync)
                            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
                        file.sync_all()
                            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
                    }
                    Err(error)
                        if error.kind() == io::ErrorKind::NotFound
                            && candidate.events.is_empty() => {}
                    Err(_) => return Err(SecurityAuditStoreOpenError::Unavailable),
                }
            }
            candidate.metadata.accepted_event_id = maximum_event;
            candidate.metadata.accepted_request_id = maximum_request;
            candidate.metadata.accepted_service_sequence = maximum_sequence;
            replace_metadata(
                &self.metadata_path,
                &self.audit_dir,
                &candidate.metadata,
                &self.instrumentation,
            )
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            self.instrumentation
                .check(AuditStoreFailurePoint::RecoveryDirectorySync)
                .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            sync_dir(&self.audit_dir).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
            candidate.degraded = false;
            Ok(candidate)
        })();
        match recovered {
            Ok(candidate) => {
                *state = candidate;
                Ok(SecurityAuditSinkHealth::Healthy)
            }
            Err(_) => {
                state.degraded = true;
                Err(SecurityAuditSinkError::Unavailable)
            }
        }
    }

    fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        self.state
            .lock()
            .map(|state| state.events.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn retained_event_count(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.events.len())
            .unwrap_or_default()
    }

    fn recent_events(&self, limit: usize) -> Vec<SecurityAuditEvent> {
        self.state
            .lock()
            .map(|state| {
                let skipped = state.events.len().saturating_sub(limit);
                state.events.iter().skip(skipped).cloned().collect()
            })
            .unwrap_or_default()
    }

    fn retained_bytes(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.retained_bytes)
            .unwrap_or_default()
    }

    fn retention_limits(&self) -> (usize, usize, Duration) {
        (self.max_events, self.max_bytes, self.max_age)
    }

    fn future_dated_records(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.future_dated_records)
            .unwrap_or_default()
    }
}

fn random_generation_id() -> Result<String, SecurityAuditStoreOpenError> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn create_private_dir(path: &Path) -> Result<(), SecurityAuditStoreOpenError> {
    fs::create_dir_all(path).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    }
    Ok(())
}

fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn write_new_metadata(
    path: &Path,
    metadata: &StoreMetadata,
    instrumentation: &AuditStoreInstrumentation,
) -> Result<(), SecurityAuditStoreOpenError> {
    let bytes =
        serde_json::to_vec(metadata).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation
        .check(AuditStoreFailurePoint::InitialMetadataWrite)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    file.write_all(&bytes)
        .and_then(|_| file.write_all(b"\n"))
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation
        .check(AuditStoreFailurePoint::InitialMetadataSync)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    file.sync_all()
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation.update(|stats| stats.metadata_file_syncs += 1);
    Ok(())
}

fn read_metadata(path: &Path) -> Result<StoreMetadata, SecurityAuditStoreOpenError> {
    let bytes = fs::read(path).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    serde_json::from_slice(&bytes).map_err(|_| SecurityAuditStoreOpenError::MalformedMetadata)
}

fn replace_metadata(
    path: &Path,
    dir: &Path,
    metadata: &StoreMetadata,
    instrumentation: &AuditStoreInstrumentation,
) -> io::Result<()> {
    let temp = dir.join("store-metadata.tmp");
    let bytes = serde_json::to_vec(metadata).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temp)?;
    instrumentation.check(AuditStoreFailurePoint::MetadataTempWrite)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    instrumentation.check(AuditStoreFailurePoint::MetadataTempSync)?;
    file.sync_all()?;
    instrumentation.update(|stats| stats.metadata_file_syncs += 1);
    instrumentation.check(AuditStoreFailurePoint::MetadataRename)?;
    fs::rename(temp, path)?;
    instrumentation.check(AuditStoreFailurePoint::MetadataDirectorySync)?;
    sync_dir(dir)?;
    instrumentation.update(|stats| {
        stats.metadata_replacements += 1;
        stats.metadata_directory_syncs += 1;
    });
    Ok(())
}

fn append_to_log(
    path: &Path,
    line: &[u8],
    instrumentation: &AuditStoreInstrumentation,
) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    instrumentation.check(AuditStoreFailurePoint::AuditLogWrite)?;
    file.write_all(line)?;
    instrumentation.update(|stats| stats.audit_log_writes += 1);
    Ok(())
}

fn sync_log_file(path: &Path, instrumentation: &AuditStoreInstrumentation) -> io::Result<()> {
    instrumentation.check(AuditStoreFailurePoint::AuditLogSync)?;
    // Opened for writing because Windows cannot sync a read-only handle.
    OpenOptions::new().append(true).open(path)?.sync_all()?;
    instrumentation.update(|stats| stats.audit_log_syncs += 1);
    Ok(())
}

fn read_records(
    path: &Path,
    metadata: &StoreMetadata,
) -> Result<(Vec<(SecurityAuditEvent, usize)>, bool), SecurityAuditStoreOpenError> {
    match fs::metadata(path) {
        Ok(file) if file.len() > (MAX_LOG_BYTES + SECURITY_AUDIT_MAX_EVENT_BYTES) as u64 => {
            return Err(SecurityAuditStoreOpenError::MalformedRecord);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(_) => return Err(SecurityAuditStoreOpenError::Unavailable),
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Err(SecurityAuditStoreOpenError::Unavailable),
    };
    let mut records = Vec::new();
    let mut start = 0;
    let mut torn = false;
    while start < bytes.len() {
        let Some(relative_end) = bytes[start..].iter().position(|byte| *byte == b'\n') else {
            torn = true;
            break;
        };
        let end = start + relative_end;
        let line = &bytes[start..end];
        start = end + 1;
        if line.is_empty() {
            continue;
        }
        let record: PersistedAuditRecord = serde_json::from_slice(line)
            .map_err(|_| SecurityAuditStoreOpenError::MalformedRecord)?;
        if record.version != RECORD_VERSION {
            return Err(SecurityAuditStoreOpenError::UnsupportedRecordVersion);
        }
        if record.store_generation_id != metadata.store_generation_id {
            return Err(SecurityAuditStoreOpenError::InconsistentStore);
        }
        records.push((record.event, line.len() + 1));
    }
    Ok((records, torn))
}

/// The complete records of a log, validated and in event id order.
struct RecoveredRecords {
    events: VecDeque<SecurityAuditEvent>,
    record_bytes: VecDeque<usize>,
    retained_bytes: usize,
    maximum_event: u64,
    maximum_request: u64,
    maximum_sequence: u64,
    future_dated_records: usize,
    out_of_order_records: usize,
}

/// Validate the complete records read from a log and put them in event id order.
///
/// The store writes records in event id order, but a log written before it took the
/// identity and wrote the record under one lock can hold a record after one with a
/// higher id, when two requests wrote at once. Ordering first lets such a log open
/// with every record kept. Event ids and service sequences must still be unique, and
/// service sequence must rise with event id. No record may be above the reserved
/// ranges.
fn recover_records(
    mut records: Vec<(SecurityAuditEvent, usize)>,
    metadata: &StoreMetadata,
    max_bytes: usize,
) -> Result<RecoveredRecords, SecurityAuditStoreOpenError> {
    let mut out_of_order_records = 0usize;
    let mut highest_so_far = 0u64;
    for (event, _) in &records {
        if event.event_id < highest_so_far {
            out_of_order_records += 1;
        }
        highest_so_far = highest_so_far.max(event.event_id);
    }
    if out_of_order_records > 0 {
        // Stable, so records with the same id stay as written and are refused below.
        records.sort_by_key(|(event, _)| event.event_id);
    }
    let mut recovered = RecoveredRecords {
        events: VecDeque::with_capacity(records.len()),
        record_bytes: VecDeque::with_capacity(records.len()),
        retained_bytes: 0,
        maximum_event: metadata.accepted_event_id,
        maximum_request: metadata.accepted_request_id,
        maximum_sequence: metadata.accepted_service_sequence,
        future_dated_records: 0,
        out_of_order_records,
    };
    let mut previous_event = 0u64;
    let mut previous_sequence = 0u64;
    for (event, bytes) in records {
        if validate_event_for_recovery(&event, bytes, max_bytes)? {
            recovered.future_dated_records = recovered.future_dated_records.saturating_add(1);
        }
        if event.event_id <= previous_event || event.service_sequence <= previous_sequence {
            return Err(SecurityAuditStoreOpenError::InconsistentStore);
        }
        previous_event = event.event_id;
        previous_sequence = event.service_sequence;
        recovered.maximum_event = recovered.maximum_event.max(event.event_id);
        recovered.maximum_request = recovered.maximum_request.max(event.request_id);
        recovered.maximum_sequence = recovered.maximum_sequence.max(event.service_sequence);
        recovered.retained_bytes = recovered
            .retained_bytes
            .checked_add(bytes)
            .ok_or(SecurityAuditStoreOpenError::InconsistentStore)?;
        recovered.events.push_back(event);
        recovered.record_bytes.push_back(bytes);
    }
    if recovered.maximum_event > metadata.reserved_event_id
        || recovered.maximum_request > metadata.reserved_request_id
        || recovered.maximum_sequence > metadata.reserved_service_sequence
    {
        return Err(SecurityAuditStoreOpenError::InconsistentStore);
    }
    Ok(recovered)
}

fn validate_event_for_recovery(
    event: &SecurityAuditEvent,
    record_bytes: usize,
    max_bytes: usize,
) -> Result<bool, SecurityAuditStoreOpenError> {
    if validate_event_common(event).is_err()
        || record_bytes > SECURITY_AUDIT_MAX_EVENT_BYTES
        || record_bytes > max_bytes
    {
        return Err(SecurityAuditStoreOpenError::MalformedRecord);
    }
    Ok(event.timestamp > SystemTime::now())
}

fn validate_event_for_append(event: &SecurityAuditEvent) -> Result<(), ()> {
    validate_event_common(event)?;
    let latest_timestamp = SystemTime::now()
        .checked_add(Duration::from_secs(5 * 60))
        .ok_or(())?;
    if event.timestamp > latest_timestamp {
        return Err(());
    }
    Ok(())
}

fn validate_event_common(event: &SecurityAuditEvent) -> Result<(), ()> {
    let bounded = |value: &str| value.len() <= crate::SECURITY_AUDIT_MAX_FIELD_BYTES;
    if event.schema_version != SECURITY_AUDIT_SCHEMA_VERSION
        || event.operations.len() > crate::SECURITY_AUDIT_MAX_OPERATIONS
        || !bounded(&event.service_identity)
        || event.timestamp.duration_since(UNIX_EPOCH).is_err()
        || security_audit_event_size(event) > SECURITY_AUDIT_MAX_EVENT_BYTES
        || event
            .workspace
            .as_deref()
            .is_some_and(|value| !bounded(value))
        || event
            .policy_version
            .as_deref()
            .is_some_and(|value| !bounded(value))
        || event
            .asserted_actor
            .as_ref()
            .is_some_and(|actor| !bounded(&actor.actor_id))
        || event
            .authenticated_principal
            .as_ref()
            .is_some_and(|principal| {
                !bounded(&principal.issuer)
                    || !bounded(&principal.subject)
                    || !bounded(&principal.authentication_provider)
                    || !bounded(&principal.authentication_method)
            })
        || event.operations.iter().any(|operation| {
            !bounded(&operation.workspace)
                || operation
                    .model
                    .as_deref()
                    .is_some_and(|value| !bounded(value))
        })
    {
        return Err(());
    }
    Ok(())
}

/// Trim the retained records if they exceed a limit, and report whether they did.
///
/// Leaves room for new records, so the next trim is not due straight away. The newest
/// record is always kept.
fn trim_retention(
    state: &mut StoreState,
    max_events: usize,
    max_bytes: usize,
    max_age: Duration,
    now: SystemTime,
) -> bool {
    let full = state.events.len() > max_events || state.retained_bytes > max_bytes;
    let trim_delay = MAX_AGE_TRIM_DELAY.min(max_age / 4);
    let expired = max_age
        .checked_add(trim_delay)
        .and_then(|age| now.checked_sub(age))
        .is_some_and(|cutoff| {
            state
                .events
                .front()
                .is_some_and(|event| event.timestamp < cutoff)
        });
    if !full && !expired {
        return false;
    }
    let (target_events, target_bytes) = if full {
        (max_events - max_events / 4, max_bytes - max_bytes / 4)
    } else {
        (max_events, max_bytes)
    };
    let newest = state.events.pop_back().zip(state.record_bytes.pop_back());
    let newest_bytes = newest.as_ref().map_or(0, |(_, bytes)| *bytes);
    state.retained_bytes -= newest_bytes;
    prune_retention(
        state,
        target_events - 1,
        target_bytes.saturating_sub(newest_bytes),
        max_age,
        now,
    );
    if let Some((event, bytes)) = newest {
        state.retained_bytes += bytes;
        state.events.push_back(event);
        state.record_bytes.push_back(bytes);
    }
    true
}

fn prune_retention(
    state: &mut StoreState,
    max_events: usize,
    max_bytes: usize,
    max_age: Duration,
    now: SystemTime,
) {
    let cutoff = now.checked_sub(max_age);
    while state.events.len() > max_events
        || state.retained_bytes > max_bytes
        || cutoff.is_some_and(|cutoff| {
            state
                .events
                .front()
                .is_some_and(|event| event.timestamp < cutoff)
        })
    {
        state.events.pop_front();
        if let Some(bytes) = state.record_bytes.pop_front() {
            state.retained_bytes = state.retained_bytes.saturating_sub(bytes);
        }
    }
}

fn compact(
    dir: &Path,
    log_path: &Path,
    metadata: &StoreMetadata,
    events: &VecDeque<SecurityAuditEvent>,
    instrumentation: &AuditStoreInstrumentation,
) -> Result<(), SecurityAuditStoreOpenError> {
    let temp_path = dir.join(COMPACTION_FILE);
    let mut temp = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temp_path)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    for event in events {
        let record = PersistedAuditRecord {
            version: RECORD_VERSION,
            store_generation_id: metadata.store_generation_id.clone(),
            event: event.clone(),
        };
        let line =
            serde_json::to_vec(&record).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
        instrumentation
            .check(AuditStoreFailurePoint::CompactionWrite)
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
        temp.write_all(&line)
            .and_then(|_| temp.write_all(b"\n"))
            .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    }
    instrumentation
        .check(AuditStoreFailurePoint::CompactionSync)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    temp.sync_all()
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation
        .check(AuditStoreFailurePoint::CompactionRename)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    fs::rename(&temp_path, log_path).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation
        .check(AuditStoreFailurePoint::CompactionDirectorySync)
        .map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    sync_dir(dir).map_err(|_| SecurityAuditStoreOpenError::Unavailable)?;
    instrumentation.update(|stats| stats.compactions += 1);
    Ok(())
}
