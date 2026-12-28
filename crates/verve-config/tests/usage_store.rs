use verve_config::{
    ConfigError, ConfigManager, SchemaDomain, UsageBatch, UsageBucket, UsageDetail, UsageDimension,
    UsageDimension::{Domain, Process},
    UsagePeriod::{Day, Hour},
    UsageStore, UsageWrite,
};

const HOUR: i64 = 3600;
const DAY: i64 = HOUR * 24;
const NOW: i64 = 20_000 * DAY;

fn batch(store: &UsageStore, sequence: u64, time: i64) -> UsageBatch {
    UsageBatch {
        token: store.token().unwrap(),
        session_id: u128::MAX,
        kernel_generation: u64::MAX,
        sequence,
        observed_at_unix_secs: time,
        upload_bytes: 10,
        download_bytes: 30,
        gaps: 1,
    }
}
fn expected(start: i64, count: u64) -> UsageBucket {
    UsageBucket {
        start_unix_secs: start,
        upload_bytes: 10 * count,
        download_bytes: 30 * count,
        gaps: count,
    }
}

#[test]
fn usage_is_opt_in_and_respects_newer_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let db = dir.path().join("usage.db");
    manager.open_state_store().unwrap();
    assert!(!db.exists());
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    assert!(matches!(
        manager.open_usage_store(NOW),
        Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::UsageDb,
            found: 99,
            ..
        })
    ));
    assert_eq!(
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn late_observations_deduplicate_across_restarts_and_group_by_utc() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    let latest = batch(&store, u64::MAX, NOW + HOUR);
    let prior = batch(&store, 2, NOW - 1);
    let earlier = batch(&store, 1, NOW + HOUR - 1);
    for item in [latest, prior, earlier] {
        assert_eq!(
            store.record(&item, NOW + HOUR).unwrap(),
            UsageWrite::Recorded
        );
    }
    drop(store);
    let mut store = manager.open_usage_store(NOW + HOUR).unwrap();
    assert_eq!(
        store.record(&earlier, NOW + HOUR).unwrap(),
        UsageWrite::Duplicate
    );
    for item in [
        UsageBatch {
            session_id: 0,
            ..earlier
        },
        UsageBatch {
            kernel_generation: 0,
            ..earlier
        },
    ] {
        assert_eq!(
            store.record(&item, NOW + HOUR).unwrap(),
            UsageWrite::Recorded
        );
    }
    assert_eq!(
        store.query(Hour, NOW - HOUR..NOW + HOUR).unwrap(),
        [expected(NOW - HOUR, 1), expected(NOW, 3)]
    );
    assert_eq!(
        store.query(Hour, NOW + HOUR..NOW + DAY).unwrap(),
        [expected(NOW + HOUR, 1)]
    );
    assert_eq!(
        store.query(Day, 0..NOW + DAY).unwrap(),
        [expected(NOW - DAY, 1), expected(NOW, 4)]
    );
}

#[test]
fn clear_rejects_queued_writes_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut writer = manager.open_usage_store(NOW).unwrap();
    let queued = batch(&writer, 1, NOW);
    writer.record(&batch(&writer, 0, NOW), NOW).unwrap();
    let token = writer.clear().unwrap();
    assert_ne!(queued.token, token);
    drop(writer);
    let mut writer = manager.open_usage_store(NOW).unwrap();
    assert_eq!(writer.token().unwrap(), token);
    assert_eq!(writer.record(&queued, NOW).unwrap(), UsageWrite::Cleared);
    for period in [Day, Hour] {
        assert!(writer.query(period, 0..i64::MAX).unwrap().is_empty());
    }
    assert_eq!(
        writer.record(&batch(&writer, 0, NOW), NOW).unwrap(),
        UsageWrite::Recorded
    );
}

#[test]
fn expiration_preserves_day_totals_and_never_reopens_expired_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    let first = batch(&store, 1, NOW);
    store.record(&first, NOW).unwrap();
    store.prune(NOW + 167 * HOUR).unwrap();
    assert_eq!(store.query(Hour, 0..i64::MAX).unwrap(), [expected(NOW, 1)]);
    drop(store);
    let mut store = manager.open_usage_store(NOW + 168 * HOUR).unwrap();
    assert_eq!(
        store.record(&first, NOW + 168 * HOUR).unwrap(),
        UsageWrite::Duplicate
    );
    assert_eq!(
        store
            .record(&batch(&store, 2, NOW), NOW + 89 * DAY)
            .unwrap(),
        UsageWrite::Recorded
    );
    assert!(store.query(Hour, 0..i64::MAX).unwrap().is_empty());
    assert_eq!(store.query(Day, 0..i64::MAX).unwrap(), [expected(NOW, 2)]);
    store.prune(NOW + 90 * DAY).unwrap();
    assert_eq!(store.record(&first, NOW).unwrap(), UsageWrite::Expired);
    assert!(store.query(Day, 0..i64::MAX).unwrap().is_empty());
}

#[test]
fn daily_overflow_rolls_back_the_hour_and_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    let mut first = batch(&store, 1, NOW);
    first.upload_bytes = i64::MAX as u64;
    store.record(&first, NOW).unwrap();
    let mut next = batch(&store, 2, NOW + HOUR);
    assert!(store.record(&next, NOW + HOUR).is_err());
    assert!(store.query(Hour, NOW + HOUR..i64::MAX).unwrap().is_empty());
    assert_eq!(
        store.query(Day, 0..i64::MAX).unwrap()[0].upload_bytes,
        i64::MAX as u64
    );
    next.upload_bytes = 0;
    assert_eq!(
        store.record(&next, NOW + HOUR).unwrap(),
        UsageWrite::Recorded
    );
}

#[test]
fn invalid_times_do_not_consume_a_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    assert!(store.record(&batch(&store, 1, -1), NOW).is_err());
    assert!(store.record(&batch(&store, 1, NOW + 1), NOW).is_err());
    assert_eq!(
        store.record(&batch(&store, 1, NOW), NOW).unwrap(),
        UsageWrite::Recorded
    );
}

fn detail(dimension: UsageDimension, name: &str) -> UsageDetail {
    UsageDetail {
        dimension,
        label: Some(name.into()),
        upload_bytes: 1,
        download_bytes: 2,
    }
}

#[test]
fn upgrade_preserves_totals_receipts_and_tokens_and_rolls_back_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut old = manager.open_usage_store(NOW).unwrap();
    let prior = batch(&old, 1, NOW);
    old.record(&prior, NOW).unwrap();
    drop(old);
    let db = rusqlite::Connection::open(dir.path().join("usage.db")).unwrap();
    db.execute_batch("DROP TABLE breakdown; PRAGMA user_version=1;")
        .unwrap();
    let version = || {
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap()
    };
    assert!(manager.open_usage_store(-1).is_err());
    assert_eq!(version(), 1);
    let mut store = manager.open_usage_store(NOW).unwrap();
    assert_eq!(version(), 2);
    assert_eq!(prior.token, store.token().unwrap());
    assert_eq!(
        store
            .record_with_details(&prior, &[detail(Process, "test.exe")], NOW)
            .unwrap(),
        UsageWrite::Duplicate
    );
    assert_eq!(store.query(Hour, NOW..NOW + 1).unwrap(), [expected(NOW, 1)]);
    assert!(
        store
            .query_details(Hour, NOW..NOW + 1, Process)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn names_are_limited_per_dimension_and_utc_interval() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    let mut names = vec![UsageDetail {
        label: None,
        ..detail(Process, "")
    }];
    names.extend((0..66).map(|n| detail(Process, &format!("app{n}.exe"))));
    names.extend([
        detail(Domain, "EXAMPLE.org"),
        detail(Domain, "example.org"),
        detail(Process, "app0.exe"),
    ]);
    let first = batch(&store, 1, NOW);
    assert_eq!(
        store.record_with_details(&first, &names, NOW).unwrap(),
        UsageWrite::Recorded
    );
    drop(store);
    let mut store = manager.open_usage_store(NOW).unwrap();
    assert_eq!(
        store.record_with_details(&first, &names, NOW).unwrap(),
        UsageWrite::Duplicate
    );
    let later = batch(&store, 2, NOW + HOUR);
    store
        .record_with_details(&later, &[detail(Process, "其他.exe")], NOW + HOUR)
        .unwrap();
    let day = store.query_details(Day, NOW..NOW + DAY, Process).unwrap();
    assert_eq!(day.len(), 65);
    assert_eq!(day[0].label, None);
    assert_eq!((day[0].upload_bytes, day[0].download_bytes), (4, 8));
    assert_eq!(day[1].label.as_deref(), Some("app0.exe"));
    assert_eq!(day[1].upload_bytes, 2);
    assert_eq!(day.iter().map(|r| r.upload_bytes).sum::<u64>(), 69);
    let hour = store
        .query_details(Hour, NOW + HOUR..NOW + DAY, Process)
        .unwrap();
    assert_eq!(hour.len(), 1);
    assert_eq!(hour[0].start_unix_secs, NOW + HOUR);
    assert_eq!(hour[0].label.as_deref(), Some("其他.exe"));
    let domains = store.query_details(Hour, NOW..NOW + HOUR, Domain).unwrap();
    assert_eq!(domains.len(), 1);
    assert_eq!(domains[0].label.as_deref(), Some("example.org"));
    assert_eq!(domains[0].download_bytes, 4);
    assert_eq!(
        store.query(Day, NOW..NOW + DAY).unwrap(),
        [expected(NOW, 2)]
    );
}

#[test]
fn unsafe_labels_are_redacted_and_the_batch_is_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    for unsafe_label in [
        "",
        ".",
        "..",
        "app\nname",
        "127.0.0.1",
        "010.000.0.1",
        "[::1]",
        "::1",
        "https://example.org/auth",
        "user@example.org",
        r"C:\users\app.exe",
        "/usr/bin/app",
        &"a".repeat(254),
    ] {
        assert!(!Process.accepts_label(unsafe_label));
        assert!(!Domain.accepts_label(unsafe_label));
    }
    for invalid in [
        "bad..name",
        "-host.test",
        "host-.test",
        "bad name",
        &"z".repeat(64),
    ] {
        assert!(!Domain.accepts_label(invalid));
    }
    let item = batch(&store, 1, NOW);
    let raw = "private.example/auth";
    let err = store
        .record_with_details(&item, &[detail(Process, "app"), detail(Domain, raw)], NOW)
        .unwrap_err();
    assert!(!err.to_string().contains(raw));
    assert!(store.query(Hour, 0..i64::MAX).unwrap().is_empty());
    assert!(
        store
            .query_details(Hour, 0..i64::MAX, Process)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .record_with_details(&item, &[detail(Process, "app")], NOW)
            .unwrap(),
        UsageWrite::Recorded
    );
}

#[test]
fn labels_expire_with_parent_totals_and_cannot_return_after_clear() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut store = manager.open_usage_store(NOW).unwrap();
    let data = [detail(Domain, "example.org")];
    let queued = batch(&store, 2, NOW);
    store
        .record_with_details(&batch(&store, 1, NOW), &data, NOW)
        .unwrap();
    store.prune(NOW + 168 * HOUR).unwrap();
    assert!(
        store
            .query_details(Hour, 0..i64::MAX, Domain)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.query_details(Day, 0..i64::MAX, Domain).unwrap().len(),
        1
    );
    store.clear().unwrap();
    assert_eq!(
        store.record_with_details(&queued, &data, NOW).unwrap(),
        UsageWrite::Cleared
    );
    assert!(
        store
            .query_details(Day, 0..i64::MAX, Domain)
            .unwrap()
            .is_empty()
    );
}
