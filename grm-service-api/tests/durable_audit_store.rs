use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use grm_service_api::{
    AuditStoreFailurePoint, AuditStoreInstrumentation, DurableSecurityAuditStore,
    SECURITY_AUDIT_SCHEMA_VERSION, SecurityAction, SecurityAuditActorAssertion,
    SecurityAuditDecision, SecurityAuditDeliveryOutcome, SecurityAuditDurabilityOutcome,
    SecurityAuditEvent, SecurityAuditMode, SecurityAuditOperation, SecurityAuditPrincipal,
    SecurityAuditReason, SecurityAuditRuntimeOutcome, SecurityAuditSink, SecurityAuditSinkError,
    SecurityAuditSinkHealth, SecurityAuditStage, SecurityAuditStoreOpenError,
    SecurityAuditStoreOpenState, SecurityAuditTransportPeer, SecurityResourceKind,
};

type PersistedRecordMutation = Box<dyn FnOnce(&mut serde_json::Value)>;

fn event(
    store: &DurableSecurityAuditStore,
    request_id: u64,
    stage: SecurityAuditStage,
) -> SecurityAuditEvent {
    let (event_id, service_sequence) = store.allocate_event_identity().unwrap();
    SecurityAuditEvent {
        event_id,
        service_sequence,
        ..unnumbered_event(request_id, stage)
    }
}

/// An event without an identity, for `append_with_next_identity` to number.
fn unnumbered_event(request_id: u64, stage: SecurityAuditStage) -> SecurityAuditEvent {
    SecurityAuditEvent {
        schema_version: SECURITY_AUDIT_SCHEMA_VERSION,
        event_id: 0,
        request_id,
        service_sequence: 0,
        timestamp: SystemTime::now(),
        service_identity: "grm-local-workspace-service".into(),
        mode: SecurityAuditMode::Mandatory,
        stage,
        transport_peer: SecurityAuditTransportPeer {
            remote_address_present: true,
            client_certificate_present: true,
        },
        authenticated_principal: None,
        asserted_actor: None,
        workspace: Some("opaque-workspace-ref".into()),
        operations: vec![SecurityAuditOperation {
            action: SecurityAction::NodeCreate,
            resource_kind: SecurityResourceKind::NodeModel,
            workspace: "opaque-workspace-ref".into(),
            model: Some("PublicModelName".into()),
        }],
        policy_version: Some("policy-v1".into()),
        decision: SecurityAuditDecision::Allow,
        reason: SecurityAuditReason::ExplicitPolicyAllow,
        runtime_outcome: SecurityAuditRuntimeOutcome::NotReached,
        durability_outcome: SecurityAuditDurabilityOutcome::NotApplicable,
        delivery_outcome: SecurityAuditDeliveryOutcome::NotReached,
    }
}

fn persisted_record_with(
    mutate: impl FnOnce(&mut serde_json::Value),
) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    let log = store.audit_directory().join("security-audit.log");
    drop(store);
    let mut value: serde_json::Value =
        serde_json::from_slice(fs::read(&log).unwrap().trim_ascii()).unwrap();
    mutate(&mut value);
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    fs::write(&log, bytes).unwrap();
    (temp, log)
}

#[test]
fn initializes_reopens_and_recovers_compound_identity_counters() {
    let temp = tempfile::tempdir().unwrap();
    let store =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    assert_eq!(
        store.recovery().open_state,
        SecurityAuditStoreOpenState::Initialized
    );
    let generation = store.store_generation_id().to_owned();
    let request_id = store.allocate_request_id().unwrap();
    let first = event(&store, request_id, SecurityAuditStage::Attempt);
    let first_event_id = first.event_id;
    let first_sequence = first.service_sequence;
    store.append(first).unwrap();
    drop(store);

    let reopened =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    assert_eq!(
        reopened.recovery().open_state,
        SecurityAuditStoreOpenState::Reopened
    );
    assert_eq!(reopened.store_generation_id(), generation);
    assert_eq!(reopened.retained_events().len(), 1);
    assert!(reopened.allocate_request_id().unwrap() > request_id);
    let next = event(
        &reopened,
        reopened.allocate_request_id().unwrap(),
        SecurityAuditStage::Authentication,
    );
    assert!(next.event_id > first_event_id);
    assert!(next.service_sequence > first_sequence);
}

#[test]
fn ignores_only_a_torn_final_record_and_rejects_malformed_complete_records() {
    let temp = tempfile::tempdir().unwrap();
    let store =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    let log = store.audit_directory().join("security-audit.log");
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{torn")
        .unwrap();
    drop(store);
    let reopened =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    assert!(reopened.recovery().ignored_torn_final_record);
    assert_eq!(reopened.retained_events().len(), 1);
    drop(reopened);

    fs::write(&log, b"{malformed}\n").unwrap();
    assert!(matches!(
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600)),
        Err(SecurityAuditStoreOpenError::MalformedRecord)
    ));
}

#[test]
fn torn_only_log_is_compacted_empty_before_a_later_append() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let log = store.audit_directory().join("security-audit.log");
    fs::write(&log, b"{torn-only").unwrap();
    drop(store);

    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(reopened.recovery().ignored_torn_final_record);
    assert!(reopened.retained_events().is_empty());
    assert_eq!(fs::metadata(&log).unwrap().len(), 0);

    let request_id = reopened.allocate_request_id().unwrap();
    reopened
        .append(event(&reopened, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    drop(reopened);

    let reopened_again = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened_again.retained_events().len(), 1);
}

#[test]
fn startup_expiry_compacts_all_records_to_empty_and_allows_reopen_and_append() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::MAX).unwrap();
    let log = store.audit_directory().join("security-audit.log");
    let request_id = store.allocate_request_id().unwrap();
    let mut expired_event = event(&store, request_id, SecurityAuditStage::Attempt);
    expired_event.timestamp = UNIX_EPOCH;
    store.append(expired_event).unwrap();
    assert!(fs::metadata(&log).unwrap().len() > 0);
    drop(store);

    let expired =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(1))
            .unwrap();
    assert!(expired.retained_events().is_empty());
    assert_eq!(fs::metadata(&log).unwrap().len(), 0);
    drop(expired);

    let reopened =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    let request_id = reopened.allocate_request_id().unwrap();
    reopened
        .append(event(
            &reopened,
            request_id,
            SecurityAuditStage::Authentication,
        ))
        .unwrap();
    drop(reopened);

    let reopened_again =
        DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    assert_eq!(reopened_again.retained_events().len(), 1);
    assert_eq!(
        reopened_again.retained_events()[0].stage,
        SecurityAuditStage::Authentication
    );
}

#[test]
fn compaction_physically_bounds_the_log_and_preserves_the_retained_suffix() {
    let temp = tempfile::tempdir().unwrap();
    let store =
        DurableSecurityAuditStore::open(temp.path(), 2, 16 * 1024, Duration::from_secs(3600))
            .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for stage in [
        SecurityAuditStage::Attempt,
        SecurityAuditStage::Authentication,
        SecurityAuditStage::Authorization,
    ] {
        store.append(event(&store, request_id, stage)).unwrap();
    }
    let retained = store.retained_events();
    assert_eq!(retained.len(), 2);
    assert_eq!(retained[0].stage, SecurityAuditStage::Authentication);
    assert_eq!(retained[1].stage, SecurityAuditStage::Authorization);
    let log = store.audit_directory().join("security-audit.log");
    assert!(fs::metadata(log).unwrap().len() < 16 * 1024);
    assert!(
        !store
            .audit_directory()
            .join("security-audit.log.compacting")
            .exists()
    );
}

#[test]
fn durable_audit_is_service_owned_and_separate_from_workspace_artifacts() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(store.audit_directory(), temp.path().join("audit"));
    assert!(
        !store
            .audit_directory()
            .starts_with(temp.path().join("workspaces"))
    );
    assert!(store.audit_directory().join("store-metadata").is_file());
}

#[test]
fn rejects_invalid_retention_and_a_second_in_process_writer() {
    let temp = tempfile::tempdir().unwrap();
    assert!(matches!(
        DurableSecurityAuditStore::open(temp.path(), 0, 1024, Duration::from_secs(1)),
        Err(SecurityAuditStoreOpenError::InvalidRetention)
    ));
    assert!(matches!(
        DurableSecurityAuditStore::open(temp.path(), 1, 0, Duration::from_secs(1)),
        Err(SecurityAuditStoreOpenError::InvalidRetention)
    ));
    assert!(matches!(
        DurableSecurityAuditStore::open(temp.path(), 1, 1024, Duration::ZERO),
        Err(SecurityAuditStoreOpenError::InvalidRetention)
    ));
    let first = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(matches!(
        DurableSecurityAuditStore::open_default(temp.path()),
        Err(SecurityAuditStoreOpenError::AlreadyOpen)
    ));
    drop(first);
    DurableSecurityAuditStore::open_default(temp.path()).unwrap();
}

#[test]
fn counter_ranges_combine_identity_reservation_and_reduce_metadata_churn() {
    let temp = tempfile::tempdir().unwrap();
    let instrumentation = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        256,
        256 * 1024,
        Duration::from_secs(3600),
        instrumentation.clone(),
    )
    .unwrap();
    let baseline = instrumentation.stats().metadata_replacements;
    for _ in 0..64 {
        store.allocate_request_id().unwrap();
    }
    assert_eq!(instrumentation.stats().metadata_replacements - baseline, 1);
    store.allocate_request_id().unwrap();
    assert_eq!(instrumentation.stats().metadata_replacements - baseline, 2);

    let before_events = instrumentation.stats().metadata_replacements;
    for _ in 0..64 {
        store.allocate_event_identity().unwrap();
    }
    assert_eq!(
        instrumentation.stats().metadata_replacements - before_events,
        1
    );
    store.allocate_event_identity().unwrap();
    assert_eq!(
        instrumentation.stats().metadata_replacements - before_events,
        2
    );
    drop(store);

    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(reopened.allocate_request_id().unwrap() > 65);
    let (event_id, sequence) = reopened.allocate_event_identity().unwrap();
    assert!(event_id > 65);
    assert!(sequence > 65);
}

#[test]
fn seven_stage_request_waits_for_the_disk_once_before_and_once_after_its_effect() {
    let temp = tempfile::tempdir().unwrap();
    let instrumentation = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        instrumentation.clone(),
    )
    .unwrap();
    let baseline = instrumentation.stats().metadata_replacements;
    let request_id = store.allocate_request_id().unwrap();
    for stage in [
        SecurityAuditStage::Attempt,
        SecurityAuditStage::Authentication,
        SecurityAuditStage::Authorization,
        SecurityAuditStage::Admission,
        SecurityAuditStage::Runtime,
        SecurityAuditStage::Durability,
        SecurityAuditStage::Delivery,
    ] {
        let event = event(&store, request_id, stage);
        if matches!(
            stage,
            SecurityAuditStage::Admission | SecurityAuditStage::Delivery
        ) {
            store.append(event).unwrap();
        } else {
            store.append_unsynced(event).unwrap();
        }
    }
    let stats = instrumentation.stats();
    // One range of request IDs and one of event IDs; accepting records needs none.
    assert_eq!(stats.metadata_replacements - baseline, 2);
    assert_eq!(stats.audit_log_writes, 7);
    assert_eq!(stats.audit_log_syncs, 2);

    store.sync().unwrap();
    assert_eq!(
        instrumentation.stats().audit_log_syncs,
        2,
        "nothing was left to sync"
    );
    drop(store);
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened.retained_events().len(), 7);
}

#[test]
fn a_full_log_is_trimmed_for_many_records_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let instrumentation = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        100,
        1024 * 1024,
        Duration::from_secs(3600),
        instrumentation.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for _ in 0..400 {
        let event = event(&store, request_id, SecurityAuditStage::Attempt);
        let newest = event.event_id;
        store.append_unsynced(event).unwrap();
        assert!(store.retained_events().len() <= 100);
        assert_eq!(store.recent_events(1)[0].event_id, newest);
    }
    // Each trim makes room for 25 more records.
    assert_eq!(instrumentation.stats().compactions, 12);
    let retained = store.retained_events();
    assert!(retained.len() >= 75);
    assert_eq!(store.retained_event_count(), retained.len());
    assert_eq!(store.recent_events(3), retained[retained.len() - 3..]);
    drop(store);

    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened.retained_events(), retained);
}

#[test]
fn a_record_stays_a_little_past_its_maximum_age_so_expiry_is_also_batched() {
    let hour = Duration::from_secs(3600);
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, hour).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let aged = |minutes: u64| {
        let mut event = event(&store, request_id, SecurityAuditStage::Attempt);
        event.timestamp = SystemTime::now() - Duration::from_secs(minutes * 60);
        event
    };
    store.append(aged(70)).unwrap();
    store.append(aged(65)).unwrap();
    store.append(aged(30)).unwrap();
    assert_eq!(store.retained_events().len(), 3);
    drop(store);

    // Opening the store applies the exact limit.
    let store = DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, hour).unwrap();
    assert_eq!(store.retained_events().len(), 1);
    drop(store);

    // Past the delay, the next record trims it.
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, hour).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for minutes in [80, 65, 30] {
        let mut aged = event(&store, request_id, SecurityAuditStage::Attempt);
        aged.timestamp = SystemTime::now() - Duration::from_secs(minutes * 60);
        store.append(aged).unwrap();
    }
    assert_eq!(store.retained_events().len(), 2);
}

#[test]
fn a_log_written_under_a_higher_limit_opens_after_the_limit_is_lowered() {
    let temp = tempfile::tempdir().unwrap();
    let store =
        DurableSecurityAuditStore::open(temp.path(), 100, 1024 * 1024, Duration::from_secs(3600))
            .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for _ in 0..60 {
        store
            .append_unsynced(event(&store, request_id, SecurityAuditStage::Attempt))
            .unwrap();
    }
    let before = store.retained_events();
    let log = store.audit_directory().join("security-audit.log");
    drop(store);
    let limit = 8 * 1024;
    assert!(fs::metadata(&log).unwrap().len() > 3 * limit as u64);

    let store = DurableSecurityAuditStore::open(temp.path(), 100, limit, Duration::from_secs(3600))
        .unwrap();
    let after = store.retained_events();
    assert!(!after.is_empty());
    assert_eq!(after, before[before.len() - after.len()..]);
    assert!(fs::metadata(&log).unwrap().len() <= limit as u64);
}

#[test]
fn nothing_is_accepted_after_a_failed_write_until_the_log_is_repaired() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let first = store.allocate_request_id().unwrap();
    store
        .append(event(&store, first, SecurityAuditStage::Attempt))
        .unwrap();
    // A write that stopped half way.
    hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
    assert!(
        store
            .append_unsynced(event(&store, first, SecurityAuditStage::Authentication))
            .is_err()
    );
    let log = store.audit_directory().join("security-audit.log");
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{\"version\":1,\"store_gen")
        .unwrap();
    assert!(
        store
            .append(event(&store, first, SecurityAuditStage::Authentication))
            .is_err(),
        "a record after a partial one would make the log unreadable"
    );
    assert!(store.sync().is_err());

    // The next request repairs the log first.
    let second = store.allocate_request_id().unwrap();
    store
        .append(event(&store, second, SecurityAuditStage::Attempt))
        .unwrap();
    assert_eq!(store.health(), SecurityAuditSinkHealth::Healthy);
    drop(store);
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(!reopened.recovery().ignored_torn_final_record);
    assert_eq!(
        reopened
            .retained_events()
            .iter()
            .map(|event| event.request_id)
            .collect::<Vec<_>>(),
        [first, second]
    );
}

#[test]
fn records_waiting_for_a_failed_sync_are_rewritten_to_a_new_file() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append_unsynced(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    hooks.fail_next(AuditStoreFailurePoint::AuditLogSync);
    assert!(store.sync().is_err());
    assert_eq!(hooks.stats().compactions, 0);
    store.try_recover().unwrap();
    // Syncing the same file again could report success without saving anything.
    assert_eq!(hooks.stats().compactions, 1);
    assert_eq!(store.retained_events().len(), 1);
}

#[test]
fn injected_append_and_metadata_failures_are_not_accepted() {
    for point in [
        AuditStoreFailurePoint::MetadataTempWrite,
        AuditStoreFailurePoint::MetadataTempSync,
        AuditStoreFailurePoint::MetadataRename,
        AuditStoreFailurePoint::MetadataDirectorySync,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let hooks = AuditStoreInstrumentation::default();
        let store = DurableSecurityAuditStore::open_with_instrumentation(
            temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            hooks.clone(),
        )
        .unwrap();
        hooks.fail_next(point);
        assert!(store.allocate_request_id().is_err(), "{point:?}");
    }

    for point in [
        AuditStoreFailurePoint::AuditLogWrite,
        AuditStoreFailurePoint::AuditLogSync,
        AuditStoreFailurePoint::FirstAuditDirectorySync,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let hooks = AuditStoreInstrumentation::default();
        let store = DurableSecurityAuditStore::open_with_instrumentation(
            temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            hooks.clone(),
        )
        .unwrap();
        let request_id = store.allocate_request_id().unwrap();
        let audit_event = event(&store, request_id, SecurityAuditStage::Attempt);
        hooks.fail_next(point);
        assert!(store.append(audit_event).is_err(), "{point:?}");
    }
}

#[test]
fn failed_range_reservation_is_retried_before_identifiers_are_issued() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    hooks.fail_next(AuditStoreFailurePoint::MetadataTempSync);
    assert!(store.allocate_event_identity().is_err());
    let issued = store.allocate_event_identity().unwrap();
    drop(store);
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let next = reopened.allocate_event_identity().unwrap();
    assert!(next.0 > issued.0);
    assert!(next.1 > issued.1);
}

#[test]
fn injected_initialization_sync_failures_prevent_open() {
    for point in [
        AuditStoreFailurePoint::ServiceRootSync,
        AuditStoreFailurePoint::InitialMetadataWrite,
        AuditStoreFailurePoint::InitialMetadataSync,
        AuditStoreFailurePoint::MetadataDirectorySync,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(format!("{point:?}"));
        let hooks = AuditStoreInstrumentation::default();
        hooks.fail_next(point);
        assert!(
            DurableSecurityAuditStore::open_with_instrumentation(
                root,
                32,
                64 * 1024,
                Duration::from_secs(3600),
                hooks,
            )
            .is_err()
        );
    }
}

#[test]
fn retained_bytes_and_maximum_event_size_are_physically_enforced() {
    let temp = tempfile::tempdir().unwrap();
    let store =
        DurableSecurityAuditStore::open(temp.path(), 32, 2 * 1024, Duration::from_secs(3600))
            .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for stage in [
        SecurityAuditStage::Attempt,
        SecurityAuditStage::Authentication,
        SecurityAuditStage::Authorization,
        SecurityAuditStage::Admission,
    ] {
        store.append(event(&store, request_id, stage)).unwrap();
    }
    assert!(
        fs::metadata(store.audit_directory().join("security-audit.log"))
            .unwrap()
            .len()
            <= 2 * 1024
    );

    let mut oversized = event(&store, request_id, SecurityAuditStage::Runtime);
    oversized.service_identity = "x".repeat(129);
    assert!(matches!(
        store.append(oversized),
        Err(SecurityAuditSinkError::EventTooLarge)
    ));
}

#[test]
fn persisted_representation_excludes_unmodeled_sensitive_content() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    let bytes = fs::read(store.audit_directory().join("security-audit.log")).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    for forbidden in [
        "graph-property-secret",
        "bearer-token-secret",
        "raw-certificate-secret",
        "/private/server/path",
        "policy-document-secret",
        "unbounded-request-body",
    ] {
        assert!(!text.contains(forbidden));
    }
}

#[test]
fn recovery_revalidates_all_bounded_event_fields() {
    let mutations: Vec<PersistedRecordMutation> = vec![
        Box::new(|value| value["event"]["service_identity"] = "x".repeat(129).into()),
        Box::new(|value| {
            let operation = value["event"]["operations"][0].clone();
            value["event"]["operations"] = serde_json::Value::Array(vec![operation; 65]);
        }),
        Box::new(|value| value["event"]["operations"][0]["workspace"] = "w".repeat(129).into()),
        Box::new(|value| value["event"]["schema_version"] = 2.into()),
        Box::new(|value| {
            let operation = value["event"]["operations"][0].clone();
            value["event"]["operations"] = serde_json::Value::Array(vec![operation; 64]);
        }),
    ];
    for mutate in mutations {
        let (temp, _) = persisted_record_with(mutate);
        assert!(matches!(
            DurableSecurityAuditStore::open_default(temp.path()),
            Err(SecurityAuditStoreOpenError::MalformedRecord)
        ));
    }
}

#[test]
fn valid_individual_field_boundaries_reopen_successfully() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let mut boundary = event(&store, request_id, SecurityAuditStage::Attempt);
    let field = "x".repeat(128);
    boundary.service_identity = field.clone();
    boundary.workspace = Some(field.clone());
    boundary.policy_version = Some(field.clone());
    boundary.asserted_actor = Some(SecurityAuditActorAssertion {
        actor_id: field.clone(),
        authenticated: false,
    });
    boundary.authenticated_principal = Some(SecurityAuditPrincipal {
        issuer: field.clone(),
        subject: field.clone(),
        authentication_provider: field.clone(),
        authentication_method: field.clone(),
    });
    boundary.operations[0].workspace = field.clone();
    boundary.operations[0].model = Some(field);
    store.append(boundary).unwrap();
    drop(store);
    assert_eq!(
        DurableSecurityAuditStore::open_default(temp.path())
            .unwrap()
            .retained_events()
            .len(),
        1
    );
}

#[test]
fn generation_conflict_metadata_corruption_and_counter_exhaustion_fail_closed() {
    let (temp, _) = persisted_record_with(|value| {
        value["store_generation_id"] = "ffffffffffffffffffffffffffffffff".into();
    });
    assert!(matches!(
        DurableSecurityAuditStore::open_default(temp.path()),
        Err(SecurityAuditStoreOpenError::InconsistentStore)
    ));

    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let metadata = store.audit_directory().join("store-metadata");
    drop(store);
    fs::write(&metadata, b"not-json\n").unwrap();
    assert!(matches!(
        DurableSecurityAuditStore::open_default(temp.path()),
        Err(SecurityAuditStoreOpenError::MalformedMetadata)
    ));

    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let metadata = store.audit_directory().join("store-metadata");
    drop(store);
    let mut value: serde_json::Value =
        serde_json::from_slice(fs::read(&metadata).unwrap().trim_ascii()).unwrap();
    value["reserved_event_id"] = u64::MAX.into();
    fs::write(&metadata, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(
        DurableSecurityAuditStore::open_default(temp.path()),
        Err(SecurityAuditStoreOpenError::CounterExhausted)
    ));
}

#[test]
fn compaction_failures_preserve_a_readable_active_log_and_leftovers_are_ignored() {
    for point in [
        AuditStoreFailurePoint::CompactionWrite,
        AuditStoreFailurePoint::CompactionSync,
        AuditStoreFailurePoint::CompactionRename,
        AuditStoreFailurePoint::CompactionDirectorySync,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let hooks = AuditStoreInstrumentation::default();
        let store = DurableSecurityAuditStore::open_with_instrumentation(
            temp.path(),
            1,
            64 * 1024,
            Duration::from_secs(3600),
            hooks.clone(),
        )
        .unwrap();
        let request_id = store.allocate_request_id().unwrap();
        store
            .append(event(&store, request_id, SecurityAuditStage::Attempt))
            .unwrap();
        hooks.fail_next(point);
        assert!(
            store
                .append(event(
                    &store,
                    request_id,
                    SecurityAuditStage::Authentication,
                ))
                .is_err(),
            "{point:?}"
        );
        drop(store);
        let reopened =
            DurableSecurityAuditStore::open(temp.path(), 1, 64 * 1024, Duration::from_secs(3600))
                .unwrap();
        assert!(!reopened.retained_events().is_empty(), "{point:?}");
    }

    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let leftover = store
        .audit_directory()
        .join("security-audit.log.compacting");
    fs::write(&leftover, b"malformed temporary bytes").unwrap();
    drop(store);
    DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(!leftover.exists());
}

#[test]
fn bounded_probe_recovers_transient_failure_and_repairs_torn_tail() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    let retained = store.retained_events();
    hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
    assert!(
        store
            .append(event(
                &store,
                request_id,
                SecurityAuditStage::Authentication
            ))
            .is_err()
    );
    assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
    assert_eq!(
        store.try_recover().unwrap(),
        SecurityAuditSinkHealth::Healthy
    );
    assert_eq!(store.retained_events(), retained);
    let log = store.audit_directory().join("security-audit.log");
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{torn")
        .unwrap();
    assert_eq!(
        store.try_recover().unwrap(),
        SecurityAuditSinkHealth::Healthy
    );
    assert!(fs::read(log).unwrap().ends_with(b"\n"));
    let next = store.allocate_event_identity().unwrap();
    assert!(next.0 > 64 && next.1 > 64);
}

#[test]
fn failed_probe_keeps_previous_memory_and_degraded_health() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    store
        .append(event(&store, request_id, SecurityAuditStage::Attempt))
        .unwrap();
    let retained = store.retained_events();
    hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
    assert!(
        store
            .append(event(
                &store,
                request_id,
                SecurityAuditStage::Authentication
            ))
            .is_err()
    );
    hooks.fail_next(AuditStoreFailurePoint::RecoveryDirectorySync);
    assert!(store.try_recover().is_err());
    assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
    assert_eq!(store.retained_events(), retained);
}

#[test]
fn probe_fails_closed_on_durable_corruption_without_replacing_memory() {
    for corruption in ["metadata", "generation", "record"] {
        let temp = tempfile::tempdir().unwrap();
        let hooks = AuditStoreInstrumentation::default();
        let store = DurableSecurityAuditStore::open_with_instrumentation(
            temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            hooks.clone(),
        )
        .unwrap();
        let request_id = store.allocate_request_id().unwrap();
        store
            .append(event(&store, request_id, SecurityAuditStage::Attempt))
            .unwrap();
        let retained = store.retained_events();
        match corruption {
            "metadata" => {
                fs::write(store.audit_directory().join("store-metadata"), b"bad\n").unwrap()
            }
            "generation" => {
                let path = store.audit_directory().join("store-metadata");
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                value["store_generation_id"] = "ffffffffffffffffffffffffffffffff".into();
                fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            "record" => fs::write(
                store.audit_directory().join("security-audit.log"),
                b"{bad}\n",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
        let _ = store.append(event(&store, request_id, SecurityAuditStage::Runtime));
        assert!(store.try_recover().is_err(), "{corruption}");
        assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
        assert_eq!(store.retained_events(), retained);
    }
}

#[test]
fn clock_rollback_recovery_retains_and_reports_future_records() {
    let (temp, _) = persisted_record_with(|value| {
        value["event"]["timestamp"] =
            serde_json::to_value(SystemTime::now() + Duration::from_secs(60 * 60)).unwrap();
    });
    let store =
        DurableSecurityAuditStore::open(temp.path(), 1, 64 * 1024, Duration::from_secs(1)).unwrap();
    assert_eq!(store.retained_events().len(), 1);
    assert_eq!(store.recovery().future_dated_records, 1);
    assert_eq!(store.future_dated_records(), 1);
}

#[test]
fn future_records_still_obey_count_and_byte_retention() {
    for (max_events, max_bytes) in [(1, 64 * 1024), (32, 1_500)] {
        let temp = tempfile::tempdir().unwrap();
        let store =
            DurableSecurityAuditStore::open(temp.path(), 32, 64 * 1024, Duration::from_secs(3600))
                .unwrap();
        let request_id = store.allocate_request_id().unwrap();
        for stage in [
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
        ] {
            store.append(event(&store, request_id, stage)).unwrap();
        }
        let log = store.audit_directory().join("security-audit.log");
        drop(store);
        let future = serde_json::to_value(SystemTime::now() + Duration::from_secs(3600)).unwrap();
        let mut output = Vec::new();
        for line in fs::read_to_string(&log).unwrap().lines() {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["event"]["timestamp"] = future.clone();
            output.extend(serde_json::to_vec(&value).unwrap());
            output.push(b'\n');
        }
        fs::write(&log, output).unwrap();
        let reopened = DurableSecurityAuditStore::open(
            temp.path(),
            max_events,
            max_bytes,
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(reopened.retained_events().len() < 3);
        assert!(reopened.future_dated_records() >= reopened.retained_events().len());
        assert!(fs::metadata(&log).unwrap().len() <= max_bytes as u64);
    }
}

#[test]
fn append_rejects_excessive_future_skew_and_pre_epoch_timestamps() {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let mut future = event(&store, request_id, SecurityAuditStage::Attempt);
    future.timestamp = SystemTime::now() + Duration::from_secs(60 * 60);
    assert!(store.append(future).is_err());
    let mut before_epoch = event(&store, request_id, SecurityAuditStage::Attempt);
    before_epoch.timestamp = UNIX_EPOCH.checked_sub(Duration::from_secs(1)).unwrap();
    assert!(store.append(before_epoch).is_err());
}

#[test]
fn recovery_syncs_complete_unaccepted_record_and_advances_accepted_high_water() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let unaccepted = event(&store, request_id, SecurityAuditStage::Attempt);
    let event_id = unaccepted.event_id;
    let sequence = unaccepted.service_sequence;
    hooks.fail_next(AuditStoreFailurePoint::AuditLogSync);
    assert!(store.append(unaccepted).is_err());
    let metadata_path = store.audit_directory().join("store-metadata");
    let before: serde_json::Value =
        serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
    assert!(before["accepted_event_id"].as_u64().unwrap() < event_id);
    assert_eq!(
        store.try_recover().unwrap(),
        SecurityAuditSinkHealth::Healthy
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
    assert_eq!(after["accepted_event_id"].as_u64(), Some(event_id));
    assert_eq!(after["accepted_request_id"].as_u64(), Some(request_id));
    assert_eq!(after["accepted_service_sequence"].as_u64(), Some(sequence));
    drop(store);
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened.retained_events().len(), 1);
    assert_eq!(reopened.retained_events()[0].event_id, event_id);
}

#[test]
fn recovery_log_or_metadata_sync_failure_remains_degraded() {
    for (failure, point) in [
        (
            AuditStoreFailurePoint::AuditLogWrite,
            AuditStoreFailurePoint::RecoveryLogSync,
        ),
        (
            AuditStoreFailurePoint::AuditLogSync,
            AuditStoreFailurePoint::CompactionSync,
        ),
        (
            AuditStoreFailurePoint::AuditLogSync,
            AuditStoreFailurePoint::MetadataTempSync,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let hooks = AuditStoreInstrumentation::default();
        let store = DurableSecurityAuditStore::open_with_instrumentation(
            temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            hooks.clone(),
        )
        .unwrap();
        let request_id = store.allocate_request_id().unwrap();
        store
            .append(event(&store, request_id, SecurityAuditStage::Attempt))
            .unwrap();
        hooks.fail_next(failure);
        assert!(
            store
                .append(event(&store, request_id, SecurityAuditStage::Attempt))
                .is_err()
        );
        let retained = store.retained_events();
        hooks.fail_next(point);
        assert!(store.try_recover().is_err(), "{point:?}");
        assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
        assert_eq!(store.retained_events(), retained);
    }
}

/// The `(event_id, service_sequence)` of each complete record, in log order.
fn log_identities(log: &std::path::Path) -> Vec<(u64, u64)> {
    fs::read(log)
        .unwrap()
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let value: serde_json::Value = serde_json::from_slice(line).unwrap();
            (
                value["event"]["event_id"].as_u64().unwrap(),
                value["event"]["service_sequence"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn rewrite_log_records(log: &std::path::Path, mutate: impl Fn(usize, &mut serde_json::Value)) {
    let mut bytes = Vec::new();
    for (index, line) in fs::read(log)
        .unwrap()
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        let mut value: serde_json::Value = serde_json::from_slice(line).unwrap();
        mutate(index, &mut value);
        bytes.extend(serde_json::to_vec(&value).unwrap());
        bytes.push(b'\n');
    }
    fs::write(log, bytes).unwrap();
}

/// The order in which twenty records with consecutive identities reach the log in
/// `out_of_order_store`: three adjacent pairs swapped, and one record that lands five
/// records late, the way two requests that take identities and then append can
/// interleave.
const WRITE_ORDER: [usize; 20] = [
    0, 1, 3, 2, 4, 6, 5, 7, 8, 10, 9, 11, 13, 14, 15, 16, 17, 12, 18, 19,
];
/// Records in `WRITE_ORDER` that follow a record with a higher event id.
const WRITTEN_OUT_OF_ORDER: usize = 4;

/// A store whose log holds `WRITE_ORDER`, written through the store's own `append`
/// as the service did before it took the identity and wrote under one lock.
fn out_of_order_store() -> (tempfile::TempDir, std::path::PathBuf, Vec<u64>) {
    let temp = tempfile::tempdir().unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let events: Vec<_> = (0..WRITE_ORDER.len())
        .map(|_| event(&store, request_id, SecurityAuditStage::Attempt))
        .collect();
    let mut ids: Vec<u64> = events.iter().map(|event| event.event_id).collect();
    for index in WRITE_ORDER {
        store.append(events[index].clone()).unwrap();
    }
    let log = store.audit_directory().join("security-audit.log");
    drop(store);
    let written: Vec<u64> = log_identities(&log).iter().map(|(id, _)| *id).collect();
    assert_ne!(written, ids, "the log must start out of order");
    ids.sort_unstable();
    (temp, log, ids)
}

fn assert_open_refused(temp: &tempfile::TempDir, case: &str) {
    assert!(
        matches!(
            DurableSecurityAuditStore::open_default(temp.path()),
            Err(SecurityAuditStoreOpenError::InconsistentStore)
        ),
        "{case}"
    );
}

#[test]
fn a_log_with_records_out_of_id_order_opens_with_them_in_id_order() {
    let (temp, log, ids) = out_of_order_store();
    let before = fs::read(&log).unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    let retained: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(retained, ids, "every record is kept, in event id order");
    let sequences: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.service_sequence)
        .collect();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(store.recovery().out_of_order_records, WRITTEN_OUT_OF_ORDER);
    assert!(!store.recovery().ignored_torn_final_record);
    assert_eq!(
        fs::read(&log).unwrap(),
        before,
        "opening does not rewrite the log just to reorder it"
    );

    // New records go after the recovered ones and the store reopens again.
    let request_id = store.allocate_request_id().unwrap();
    store
        .append_with_next_identity(
            unnumbered_event(request_id, SecurityAuditStage::Attempt),
            true,
        )
        .unwrap();
    let newest = store.retained_events().last().unwrap().event_id;
    assert!(newest > *ids.last().unwrap());
    drop(store);
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened.retained_events().len(), ids.len() + 1);
    assert_eq!(reopened.retained_events().last().unwrap().event_id, newest);
}

#[test]
fn a_torn_final_record_after_out_of_order_records_is_still_ignored() {
    let (temp, log, ids) = out_of_order_store();
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{torn")
        .unwrap();
    let store = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert!(store.recovery().ignored_torn_final_record);
    let retained: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(retained, ids);
    // Repairing the tail rewrites the log, and it is written in event id order.
    let written: Vec<u64> = log_identities(&log).iter().map(|(id, _)| *id).collect();
    assert_eq!(written, ids);
}

#[test]
fn compaction_writes_out_of_order_records_back_in_id_order() {
    let (temp, log, ids) = out_of_order_store();
    // A lower count limit makes opening drop the oldest records and rewrite the log.
    let store =
        DurableSecurityAuditStore::open(temp.path(), 15, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    let kept = &ids[ids.len() - 15..];
    let retained: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(retained, kept, "retention drops the lowest event ids");
    let written = log_identities(&log);
    assert_eq!(written.iter().map(|(id, _)| *id).collect::<Vec<_>>(), kept);
    assert!(written.windows(2).all(|pair| pair[0].1 < pair[1].1));
    drop(store);
    let reopened =
        DurableSecurityAuditStore::open(temp.path(), 15, 64 * 1024, Duration::from_secs(3600))
            .unwrap();
    assert_eq!(reopened.recovery().out_of_order_records, 0);
}

#[test]
fn out_of_order_logs_still_refuse_duplicates_reused_sequences_and_foreign_records() {
    // Two records with the same event id.
    let (temp, log, ids) = out_of_order_store();
    rewrite_log_records(&log, |index, value| {
        if index == 5 {
            value["event"]["event_id"] = ids[0].into();
        }
    });
    assert_open_refused(&temp, "duplicate event id");

    // Two records with the same service sequence.
    let (temp, log, _) = out_of_order_store();
    let first_sequence = log_identities(&log)[0].1;
    rewrite_log_records(&log, |index, value| {
        if index == 7 {
            value["event"]["service_sequence"] = first_sequence.into();
        }
    });
    assert_open_refused(&temp, "duplicate service sequence");

    // Service sequence falls while event id rises: ordering by event id leaves the
    // sequences out of order, which is refused.
    let (temp, log, _) = out_of_order_store();
    let identities = log_identities(&log);
    let (low, high) = (identities[0].1, identities[1].1);
    rewrite_log_records(&log, |index, value| match index {
        0 => value["event"]["service_sequence"] = high.into(),
        1 => value["event"]["service_sequence"] = low.into(),
        _ => {}
    });
    assert_open_refused(&temp, "sequence falls as event id rises");

    // A record above the reserved event id range.
    let (temp, log, _) = out_of_order_store();
    let metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(log.parent().unwrap().join("store-metadata")).unwrap())
            .unwrap();
    let reserved = metadata["reserved_event_id"].as_u64().unwrap();
    rewrite_log_records(&log, |index, value| {
        if index == 2 {
            value["event"]["event_id"] = (reserved + 1).into();
            value["event"]["service_sequence"] = (reserved + 1).into();
        }
    });
    assert_open_refused(&temp, "record above the reserved range");

    // A record from another store generation.
    let (temp, log, _) = out_of_order_store();
    rewrite_log_records(&log, |index, value| {
        if index == 3 {
            value["store_generation_id"] = "ffffffffffffffffffffffffffffffff".into();
        }
    });
    assert_open_refused(&temp, "foreign store generation");
}

#[test]
fn recovery_probe_accepts_records_out_of_id_order() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        64,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let events: Vec<_> = (0..WRITE_ORDER.len())
        .map(|_| event(&store, request_id, SecurityAuditStage::Attempt))
        .collect();
    let mut ids: Vec<u64> = events.iter().map(|event| event.event_id).collect();
    ids.sort_unstable();
    for index in WRITE_ORDER {
        store.append(events[index].clone()).unwrap();
    }
    hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
    assert!(
        store
            .append(event(&store, request_id, SecurityAuditStage::Runtime))
            .is_err()
    );
    assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
    assert_eq!(
        store.try_recover().unwrap(),
        SecurityAuditSinkHealth::Healthy
    );
    let retained: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(retained, ids);

    // And again with a torn tail, which the probe repairs by rewriting in id order.
    let log = store.audit_directory().join("security-audit.log");
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{torn")
        .unwrap();
    assert_eq!(
        store.try_recover().unwrap(),
        SecurityAuditSinkHealth::Healthy
    );
    let written: Vec<u64> = log_identities(&log).iter().map(|(id, _)| *id).collect();
    assert_eq!(written, ids);
}

#[test]
fn recovery_probe_still_refuses_duplicate_event_ids() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        64,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    let first = event(&store, request_id, SecurityAuditStage::Attempt);
    store.append(first.clone()).unwrap();
    store
        .append(event(
            &store,
            request_id,
            SecurityAuditStage::Authentication,
        ))
        .unwrap();
    let retained = store.retained_events();
    let log = store.audit_directory().join("security-audit.log");
    rewrite_log_records(&log, |index, value| {
        if index == 1 {
            value["event"]["event_id"] = first.event_id.into();
        }
    });
    hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
    let _ = store.append(event(&store, request_id, SecurityAuditStage::Runtime));
    assert!(store.try_recover().is_err());
    assert_eq!(store.health(), SecurityAuditSinkHealth::Degraded);
    assert_eq!(store.retained_events(), retained);
}

#[test]
fn records_from_concurrent_writers_reach_the_log_in_id_order() {
    const THREADS: usize = 8;
    const RECORDS: usize = 40;
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(DurableSecurityAuditStore::open_default(temp.path()).unwrap());
    let barrier = Arc::new(std::sync::Barrier::new(THREADS));
    let writers: Vec<_> = (0..THREADS)
        .map(|_| {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let request_id = store.allocate_request_id().unwrap();
                for record in 0..RECORDS {
                    // Like a request: mostly unsynced, with a durable record now and then.
                    let durable = record % 4 == 3;
                    store
                        .append_with_next_identity(
                            unnumbered_event(request_id, SecurityAuditStage::Runtime),
                            durable,
                        )
                        .unwrap();
                }
                store.sync().unwrap();
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let log = store.audit_directory().join("security-audit.log");
    let in_memory: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    // Every writer has finished, so this releases the store.
    drop(store);

    let written = log_identities(&log);
    assert_eq!(written.len(), THREADS * RECORDS);
    assert!(
        written
            .windows(2)
            .all(|pair| pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1),
        "event ids and service sequences rise strictly through the log"
    );
    assert_eq!(
        written.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        in_memory
    );
    let reopened = DurableSecurityAuditStore::open_default(temp.path()).unwrap();
    assert_eq!(reopened.retained_events().len(), THREADS * RECORDS);
    assert_eq!(reopened.recovery().out_of_order_records, 0);
}

#[test]
fn numbering_and_writing_in_one_step_still_waits_for_the_disk_twice_per_request() {
    let temp = tempfile::tempdir().unwrap();
    let instrumentation = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        instrumentation.clone(),
    )
    .unwrap();
    let request_id = store.allocate_request_id().unwrap();
    for stage in [
        SecurityAuditStage::Attempt,
        SecurityAuditStage::Authentication,
        SecurityAuditStage::Authorization,
        SecurityAuditStage::Admission,
        SecurityAuditStage::Runtime,
        SecurityAuditStage::Durability,
        SecurityAuditStage::Delivery,
    ] {
        let durable = matches!(
            stage,
            SecurityAuditStage::Admission | SecurityAuditStage::Delivery
        );
        store
            .append_with_next_identity(unnumbered_event(request_id, stage), durable)
            .unwrap();
    }
    let stats = instrumentation.stats();
    assert_eq!(stats.audit_log_writes, 7);
    assert_eq!(stats.audit_log_syncs, 2);
    let ids: Vec<u64> = store
        .retained_events()
        .iter()
        .map(|event| event.event_id)
        .collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(ids.iter().all(|id| *id != 0));
}
