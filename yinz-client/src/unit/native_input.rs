use super::*;
use crate::update::resume::{
    entry, NativeCallbacks, NativeClaim, NativeEnvelope, NativeRecord, NATIVE_RECORD_VERSION,
};
use std::{
    collections::BTreeMap,
    fs::Permissions,
    os::unix::fs::{symlink, PermissionsExt},
};
use yinz_types::session_update::ServerIdentity;

fn operation() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x361)
}

fn client() -> ClientId {
    ClientId::new(7)
}

fn grant(generation: u32, instance: &str) -> update_client::NativeClaim {
    update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(u128::from(generation) << 64 | instance.len() as u128),
        generation,
        destination: ServerIdentity {
            server_pid: 40,
            server_instance: instance.into(),
        },
    }
}

fn here() -> Executables {
    let running = ExecutableIdentity::current().unwrap();
    Executables {
        forward: running,
        rollback: running,
    }
}

fn state() -> serde_json::Value {
    serde_json::json!({"text": "verified state", "items": [1, 2.5, "three"]})
}

fn record_with(executables: Executables) -> (yinz_test_support::SyncedFixture, BoundRecord) {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let record =
        BoundRecord::create_in(root.path(), operation(), client(), executables, &state()).unwrap();
    (root, record)
}

fn fresh() -> (yinz_test_support::SyncedFixture, BoundRecord) {
    record_with(here())
}

fn code<T>(result: Result<T>) -> &'static str {
    match result {
        Ok(_) => panic!("expected a typed refusal"),
        Err(error) => input_error(&error)
            .unwrap_or_else(|| panic!("untyped refusal: {error:#}"))
            .code(),
    }
}

fn refusal<T>(result: Result<T>) -> NativeInputError {
    match result {
        Ok(_) => panic!("expected a typed refusal"),
        Err(error) => input_error(&error)
            .unwrap_or_else(|| panic!("untyped refusal: {error:#}"))
            .clone(),
    }
}

/// Every entry's name, inode and bytes, for asserting that a refusal changed nothing.
fn snapshot(record: &BoundRecord) -> BTreeMap<String, (u64, Vec<u8>)> {
    let directory = record.path().parent().unwrap().to_owned();
    std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.path().symlink_metadata().unwrap();
            let bytes = std::fs::read(entry.path()).unwrap_or_default();
            (
                entry.file_name().to_string_lossy().into_owned(),
                (metadata.ino(), bytes),
            )
        })
        .collect()
}

fn entry_path(record: &BoundRecord, entry: Entry) -> PathBuf {
    record.path().with_file_name(entry.file_name())
}

/// Rewrite an entry's JSON in place, keeping its inode, mode and link count.
fn rewrite(record: &BoundRecord, entry: Entry, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = entry_path(record, entry);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut value);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
}

#[test]
fn native_input_binding_mismatch_is_refused_per_field() {
    type Edit = fn(&mut serde_json::Value);
    let cases: [(Entry, Edit, NativeInputError); 6] = [
        (
            Entry::Original,
            |value| value["binding"]["operation"] = uuid::Uuid::from_u128(9).to_string().into(),
            NativeInputError::BindingMismatch(BindingField::Operation),
        ),
        (
            Entry::Original,
            |value| value["binding"]["source_client"] = 8.into(),
            NativeInputError::BindingMismatch(BindingField::SourceClient),
        ),
        (
            Entry::Original,
            |value| value["binding"]["role"] = "backup".into(),
            NativeInputError::BindingMismatch(BindingField::Role),
        ),
        (
            Entry::Original,
            |value| value["state"]["text"] = "tampered".into(),
            NativeInputError::BindingMismatch(BindingField::StateDigest),
        ),
        (
            Entry::Backup,
            |value| value["binding"]["role"] = "original".into(),
            NativeInputError::BindingMismatch(BindingField::Role),
        ),
        (
            Entry::Backup,
            |value| value["state"]["text"] = "tampered".into(),
            NativeInputError::BindingMismatch(BindingField::StateDigest),
        ),
    ];
    for (entry, edit, expected) in cases {
        let (_root, mut record) = fresh();
        let ticket = record
            .authorize(Direction::Forward, &grant(1, "a"))
            .unwrap();
        rewrite(&record, entry, edit);
        let before = snapshot(&record);
        assert_eq!(refusal(open_input(&record.path(), &ticket)), expected);
        assert_eq!(snapshot(&record), before, "{entry} {expected:?}");
    }

    // The backup binds a different digest than the original: both are self-consistent.
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    rewrite(&record, Entry::Backup, |value| {
        value["state"]["text"] = "other".into();
        let digest = state_digest(&serde_json::to_vec(&value["state"]).unwrap());
        value["binding"]["state_sha256"] = digest.into();
    });
    assert_eq!(
        refusal(open_input(&record.path(), &ticket)),
        NativeInputError::BindingMismatch(BindingField::StateDigest)
    );

    // The rollback executable is not the running one.
    let mut executables = here();
    executables.rollback.ino ^= 1;
    let (_root, mut record) = record_with(executables);
    let rollback = record
        .authorize(Direction::Rollback, &grant(1, "a"))
        .unwrap();
    let before = snapshot(&record);
    assert_eq!(
        refusal(open_input(&record.path(), &rollback)),
        NativeInputError::BindingMismatch(BindingField::Executable)
    );
    assert_eq!(snapshot(&record), before);
    let forward = record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    open_input(&record.path(), &forward).unwrap();
}

#[test]
fn native_input_attempt_mismatch_is_refused() {
    let (_root, mut record) = fresh();
    let path = record.path();
    assert_eq!(
        refusal(open_input(
            &path,
            &AttemptTicket {
                direction: Direction::Forward,
                sequence: 1,
                fingerprint: grant(1, "a").fingerprint(),
            }
        )),
        NativeInputError::EntryMissing(Entry::Attempt)
    );
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let second = record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    assert_eq!((first.sequence, second.sequence), (1, 2));
    let before = snapshot(&record);
    // An older sequence and a superseded grant.
    assert_eq!(code(open_input(&path, &first)), "stale-attempt");
    let superseded = AttemptTicket {
        fingerprint: first.fingerprint.clone(),
        ..second.clone()
    };
    assert_eq!(code(open_input(&path, &superseded)), "stale-attempt");
    let wrong_direction = AttemptTicket {
        direction: Direction::Rollback,
        ..second.clone()
    };
    assert_eq!(
        refusal(open_input(&path, &wrong_direction)),
        NativeInputError::BindingMismatch(BindingField::Direction)
    );
    assert_eq!(snapshot(&record), before);

    for (field, value, expected) in [
        (
            "operation",
            serde_json::Value::from(uuid::Uuid::from_u128(9).to_string()),
            BindingField::Operation,
        ),
        ("source_client", 8.into(), BindingField::SourceClient),
    ] {
        let (_root, mut record) = fresh();
        let ticket = record
            .authorize(Direction::Forward, &grant(1, "a"))
            .unwrap();
        rewrite(&record, Entry::Attempt, |attempt| attempt[field] = value);
        let before = snapshot(&record);
        assert_eq!(
            refusal(open_input(&record.path(), &ticket)),
            NativeInputError::BindingMismatch(expected)
        );
        assert_eq!(snapshot(&record), before);
    }
    open_input(&path, &second).unwrap();
}

#[test]
fn native_input_authorize_is_monotonic_within_a_destination_only() {
    let (_root, mut record) = fresh();
    assert_eq!(
        record
            .authorize(Direction::Forward, &grant(3, "new"))
            .unwrap()
            .sequence,
        1
    );
    // An older grant from the same destination is refused and changes nothing.
    let before = snapshot(&record);
    assert_eq!(
        code(record.authorize(Direction::Forward, &grant(2, "new"))),
        "older-generation"
    );
    assert_eq!(snapshot(&record), before);
    // Generations restart for another destination or a restarted server (a new instance), so a
    // rollback grant from the old destination authorizes the next attempt.
    let rollback = record
        .authorize(Direction::Rollback, &grant(1, "old"))
        .unwrap();
    assert_eq!(rollback.sequence, 2);
    let restarted = record
        .authorize(Direction::Rollback, &grant(1, "old-restarted"))
        .unwrap();
    assert_eq!(restarted.sequence, 3);
    // The same generation from the same destination is not older.
    let reissued = record
        .authorize(Direction::Forward, &grant(1, "old-restarted"))
        .unwrap();
    assert_eq!(reissued.sequence, 4);
    open_input(&record.path(), &reissued).unwrap();
}

#[test]
fn native_input_authorize_reports_busy_and_recovers_stale_staging() {
    let (_root, mut record) = fresh();
    let directory = File::open(record.path().parent().unwrap()).unwrap();
    let held = Flock::lock(directory, FlockArg::LockExclusiveNonblock).unwrap();
    assert_eq!(
        code(record.authorize(Direction::Forward, &grant(1, "a"))),
        "authorize-busy"
    );
    assert!(!entry_path(&record, Entry::Attempt).exists());
    drop(held);

    let staging = entry_path(&record, Entry::Staging);
    std::fs::write(&staging, "partial").unwrap();
    std::fs::set_permissions(&staging, Permissions::from_mode(0o600)).unwrap();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    assert!(!staging.exists());
    assert_eq!(ticket.sequence, 1);
    open_input(&record.path(), &ticket).unwrap();

    // An unsafe staging entry is never removed or followed.
    let target = record.path().with_file_name("elsewhere");
    std::fs::write(&target, "keep").unwrap();
    symlink(&target, &staging).unwrap();
    assert_eq!(
        refusal(record.authorize(Direction::Forward, &grant(2, "a"))),
        NativeInputError::Unsafe(Entry::Staging, "symbolic link")
    );
    assert!(staging.is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    open_input(&record.path(), &ticket).unwrap();
}

#[test]
fn native_input_entry_names_are_exact() {
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let staging = entry_path(&record, Entry::Staging);
    std::fs::write(&staging, "{}").unwrap();
    std::fs::set_permissions(&staging, Permissions::from_mode(0o600)).unwrap();
    let before = snapshot(&record);
    for entry in [Entry::Backup, Entry::Marker, Entry::Attempt, Entry::Staging] {
        assert_eq!(
            code(open_input(&entry_path(&record, entry), &ticket)),
            "unsupported-entry",
            "{entry}"
        );
        assert_eq!(
            code(BoundRecord::adopt(
                &entry_path(&record, entry),
                operation(),
                client()
            )),
            "unsupported-entry"
        );
    }
    let other = record
        .path()
        .with_file_name(".yinz-client-resume-native-other");
    assert_eq!(code(open_input(&other, &ticket)), "unsupported-entry");
    assert!(open_input(&record.path().with_file_name("unrelated"), &ticket).is_err());
    assert_eq!(snapshot(&record), before);
}

#[test]
fn native_input_entries_refuse_mode_link_and_symlink_changes() {
    for entry in [
        Entry::Original,
        Entry::Backup,
        Entry::Attempt,
        Entry::Marker,
    ] {
        type Damage = fn(&Path) -> Box<dyn FnOnce()>;
        let damages: [(&str, Damage); 3] = [
            ("mode", |path| {
                std::fs::set_permissions(path, Permissions::from_mode(0o640)).unwrap();
                let path = path.to_owned();
                Box::new(move || {
                    std::fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap()
                })
            }),
            ("link", |path| {
                let link = path.with_file_name("extra-link");
                std::fs::hard_link(path, &link).unwrap();
                Box::new(move || std::fs::remove_file(link).unwrap())
            }),
            ("symlink", |path| {
                let moved = path.with_file_name("moved");
                std::fs::rename(path, &moved).unwrap();
                symlink(&moved, path).unwrap();
                let path = path.to_owned();
                Box::new(move || {
                    std::fs::remove_file(&path).unwrap();
                    std::fs::rename(moved, path).unwrap();
                })
            }),
        ];
        for (name, damage) in damages {
            let (_root, mut record) = fresh();
            let mut ticket = record
                .authorize(Direction::Forward, &grant(1, "a"))
                .unwrap();
            if entry == Entry::Marker {
                open_input(&record.path(), &ticket)
                    .unwrap()
                    .consume()
                    .unwrap();
                ticket = record
                    .authorize(Direction::Rollback, &grant(2, "a"))
                    .unwrap();
            }
            let restore = damage(&entry_path(&record, entry));
            let before = snapshot(&record);
            assert_eq!(
                code(open_input(&record.path(), &ticket)),
                "unsafe",
                "{entry} {name}"
            );
            assert_eq!(snapshot(&record), before, "{entry} {name}");
            restore();
            open_input(&record.path(), &ticket).unwrap();
        }
    }

    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let directory = record.path().parent().unwrap().to_owned();
    std::fs::set_permissions(&directory, Permissions::from_mode(0o750)).unwrap();
    assert!(open_input(&record.path(), &ticket).is_err());
    std::fs::set_permissions(&directory, Permissions::from_mode(0o700)).unwrap();
    let link = directory.with_file_name("linked-record");
    symlink(&directory, &link).unwrap();
    assert!(open_input(&link.join(ORIGINAL_FILE), &ticket).is_err());
    open_input(&record.path(), &ticket).unwrap();
}

#[test]
fn native_input_claims_detect_rebound_entries() {
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let input = open_input(&record.path(), &ticket).unwrap();
    let original = record.path();
    let moved = original.with_file_name("moved");
    std::fs::rename(&original, &moved).unwrap();
    std::fs::copy(&moved, &original).unwrap();
    std::fs::set_permissions(&original, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        refusal(input.decode::<serde_json::Value>()),
        NativeInputError::EntryRebound(Entry::Original)
    );
    let before = snapshot(&record);
    assert_eq!(
        refusal(input.consume()),
        NativeInputError::EntryRebound(Entry::Original)
    );
    assert_eq!(snapshot(&record), before);
}

#[test]
fn native_input_missing_original_without_marker_fails() {
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Rollback, &grant(1, "a"))
        .unwrap();
    std::fs::remove_file(record.path()).unwrap();
    let before = snapshot(&record);
    assert_eq!(
        code(open_input(&record.path(), &ticket)),
        "missing-without-consumption"
    );
    assert_eq!(
        code(BoundRecord::adopt(&record.path(), operation(), client())),
        "missing-without-consumption"
    );
    assert_eq!(snapshot(&record), before);
}

#[test]
fn native_input_consumed_original_selects_the_backup_only_for_a_newer_attempt() {
    let (_root, mut record) = fresh();
    let forward = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let input = open_input(&record.path(), &forward).unwrap();
    assert_eq!(input.role(), Role::Original);
    assert_eq!(input.attempt(), &forward);
    assert_eq!(input.grant(), &grant(1, "a"));
    assert_eq!(input.decode::<serde_json::Value>().unwrap(), state());
    let admitted = input.consume().unwrap();
    assert_eq!(admitted.consumed(), Role::Original);
    assert!(!record.path().exists());
    assert!(entry_path(&record, Entry::Marker).exists());
    assert!(entry_path(&record, Entry::Backup).exists());
    drop(admitted);

    // The consumer's own relaunch (a lost reply) is told to authorize a newer attempt.
    let before = snapshot(&record);
    assert_eq!(
        code(open_input(&record.path(), &forward)),
        "already-consumed-by-attempt"
    );
    assert_eq!(snapshot(&record), before);

    let adopted = BoundRecord::adopt(&record.path(), operation(), client()).unwrap();
    assert_eq!(adopted.executables(), here());
    drop(adopted);
    assert_eq!(snapshot(&record), before);

    let rollback = record
        .authorize(Direction::Rollback, &grant(2, "a"))
        .unwrap();
    let input = open_input(&record.path(), &rollback).unwrap();
    assert_eq!(input.role(), Role::Backup);
    assert_eq!(input.decode::<serde_json::Value>().unwrap(), state());
    let before = snapshot(&record);
    let admitted = input.consume().unwrap();
    assert_eq!(admitted.consumed(), Role::Backup);
    assert_eq!(snapshot(&record), before);
    let retired = admitted.retire();
    assert_eq!(
        retired,
        CleanupOutcome {
            original: EntryOutcome::Absent,
            backup: EntryOutcome::Removed,
            marker: EntryOutcome::Removed,
            attempt: EntryOutcome::Removed,
            staging: EntryOutcome::Absent,
            marker_staging: EntryOutcome::Absent,
            directory: EntryOutcome::Removed,
        }
    );
    assert!(retired.complete());
    // A retired record is never a successful claim.
    assert!(open_input(&record.path(), &rollback).is_err());
    assert_eq!(
        discard_unclaimed(&record.path()).unwrap(),
        CleanupOutcome::absent()
    );
}

fn write_marker(record: &BoundRecord, ticket: &AttemptTicket, original: FileId) {
    let (binding, _) = read_bound(&File::open(entry_path(record, Entry::Backup)).unwrap()).unwrap();
    let marker = ConsumedMarker {
        kind: MARKER_KIND.into(),
        version: MARKER_RECORD_VERSION,
        operation: operation(),
        source_client: client(),
        direction: ticket.direction,
        sequence: ticket.sequence,
        grant_fingerprint: ticket.fingerprint.clone(),
        original,
        state_sha256: binding.state_sha256,
    };
    let path = entry_path(record, Entry::Marker);
    std::fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn native_input_marker_with_a_present_original_completes_idempotently() {
    // A crash or lost reply between the marker write and the unlink.
    let (_root, mut record) = fresh();
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let original = FileId::of(&record.path().metadata().unwrap());
    write_marker(&record, &first, original);
    let second = record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    // A staged marker left by a writer that crashed before its rename is replaced.
    let staged = entry_path(&record, Entry::MarkerStaging);
    std::fs::write(&staged, "partial").unwrap();
    std::fs::set_permissions(&staged, Permissions::from_mode(0o600)).unwrap();
    let admitted = open_input(&record.path(), &second)
        .unwrap()
        .consume()
        .unwrap();
    assert!(!record.path().exists());
    assert!(!staged.exists());
    drop(admitted);
    // The completing attempt republished the marker under its own attempt.
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(entry_path(&record, Entry::Marker)).unwrap())
            .unwrap();
    assert_eq!(marker["sequence"], second.sequence);
    assert_eq!(marker["grant_fingerprint"], second.fingerprint.as_str());
    assert_eq!(marker["original"]["ino"], original.ino);
    // So its own relaunch (a lost reply) is told to authorize a newer attempt, unchanged.
    let before = snapshot(&record);
    assert_eq!(
        code(open_input(&record.path(), &second)),
        "already-consumed-by-attempt"
    );
    assert_eq!(snapshot(&record), before);
    let third = record
        .authorize(Direction::Rollback, &grant(3, "a"))
        .unwrap();
    assert_eq!(
        open_input(&record.path(), &third).unwrap().role(),
        Role::Backup
    );

    // A marker naming another original inode means the original was rebound.
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let mut other = FileId::of(&record.path().metadata().unwrap());
    other.ino ^= 1;
    write_marker(&record, &ticket, other);
    let input = open_input(&record.path(), &ticket).unwrap();
    let before = snapshot(&record);
    assert_eq!(
        refusal(input.consume()),
        NativeInputError::EntryRebound(Entry::Original)
    );
    assert_eq!(snapshot(&record), before);
}

#[test]
fn native_input_partial_retire_retry_completes_with_explicit_outcomes() {
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    drop(
        open_input(&record.path(), &ticket)
            .unwrap()
            .consume()
            .unwrap(),
    );
    // Retire removed the backup, then stopped.
    std::fs::remove_file(entry_path(&record, Entry::Backup)).unwrap();
    let path = record.hand_off();
    assert_eq!(
        discard_unclaimed(&path).unwrap(),
        CleanupOutcome {
            original: EntryOutcome::Absent,
            backup: EntryOutcome::Absent,
            marker: EntryOutcome::Removed,
            attempt: EntryOutcome::Removed,
            staging: EntryOutcome::Absent,
            marker_staging: EntryOutcome::Absent,
            directory: EntryOutcome::Removed,
        }
    );
    assert_eq!(discard_unclaimed(&path).unwrap(), CleanupOutcome::absent());
}

#[test]
fn native_input_discard_unclaimed_reports_busy_and_retains_replacements() {
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let held = open_input(&record.path(), &ticket).unwrap();
    let before = snapshot(&record);
    assert_eq!(code(discard_unclaimed(&record.path())), "busy");
    assert_eq!(snapshot(&record), before);
    drop(held);

    let marker = entry_path(&record, Entry::Marker);
    std::fs::write(&marker, "unexpected").unwrap();
    std::fs::set_permissions(&marker, Permissions::from_mode(0o644)).unwrap();
    let path = record.hand_off();
    let outcome = discard_unclaimed(&path).unwrap();
    assert_eq!(outcome.original, EntryOutcome::Removed);
    assert_eq!(outcome.backup, EntryOutcome::Removed);
    assert_eq!(outcome.attempt, EntryOutcome::Removed);
    assert!(matches!(outcome.marker, EntryOutcome::Retained(_)));
    assert!(matches!(outcome.directory, EntryOutcome::Retained(_)));
    assert!(!outcome.complete());
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "unexpected");
}

/// Complete keeps a launched original's record, and `--resume-client` recovers it, while it is
/// recoverable on disk (#428). The answer never depends on a live claim.
#[test]
fn native_input_record_recoverable_follows_durable_state_without_claims() {
    // Fresh: the original is present, with or without a holder.
    let (_root, mut record) = fresh();
    let path = record.path();
    assert!(record_recoverable(&path, operation(), client()).unwrap());
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let held = open_input(&path, &ticket).unwrap();
    let before = snapshot(&record);
    assert!(record_recoverable(&path, operation(), client()).unwrap());
    assert_eq!(snapshot(&record), before, "the check writes nothing");
    assert!(held.authority_current().unwrap(), "and claims nothing");

    // Consumed: a bound marker plus the backup, the original unlinked, holder gone.
    drop(held.consume().unwrap());
    assert!(!path.exists());
    assert!(record_recoverable(&path, operation(), client()).unwrap());

    // Another operation or client is a refusal, never a quiet answer.
    assert_eq!(
        code(record_recoverable(
            &path,
            uuid::Uuid::from_u128(0x362),
            client()
        )),
        "binding-mismatch"
    );
    assert_eq!(
        code(record_recoverable(&path, operation(), ClientId::new(8))),
        "binding-mismatch"
    );

    // Partially retired: the backup is gone, so nothing is left to admit.
    std::fs::remove_file(entry_path(&record, Entry::Backup)).unwrap();
    assert!(!record_recoverable(&path, operation(), client()).unwrap());

    // Absent: the whole directory is gone.
    assert!(discard_unclaimed(&path).unwrap().complete());
    assert!(!record_recoverable(&path, operation(), client()).unwrap());
    record.hand_off();
}

#[test]
fn native_input_authority_turns_false_after_a_newer_authorize() {
    let (_root, mut record) = fresh();
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let input = open_input(&record.path(), &first).unwrap();
    assert!(input.authority_current().unwrap());
    // A later launch is busy while the holder lives, and the lock is never stolen.
    let second = record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    assert!(!input.authority_current().unwrap());
    assert_eq!(
        refusal(open_input(&record.path(), &second)),
        NativeInputError::Busy(Entry::Original)
    );
    assert_eq!(
        input.relinquish(),
        Relinquished {
            role: Role::Original
        }
    );
    let admitted = open_input(&record.path(), &second)
        .unwrap()
        .consume()
        .unwrap();
    assert!(admitted.authority_current().unwrap());
    let third = record
        .authorize(Direction::Rollback, &grant(3, "a"))
        .unwrap();
    assert!(!admitted.authority_current().unwrap());
    assert_eq!(
        refusal(open_input(&record.path(), &third)),
        NativeInputError::Busy(Entry::Backup)
    );
    assert_eq!(admitted.relinquish(), Relinquished { role: Role::Backup });
    assert_eq!(
        open_input(&record.path(), &third).unwrap().role(),
        Role::Backup
    );
    // A stale holder that relaunches is refused before it can claim again.
    assert_eq!(code(open_input(&record.path(), &second)), "stale-attempt");
}

#[test]
fn native_input_entry_refuses_revision_and_malformed_expectations_before_opening() {
    let ticket = AttemptTicket {
        direction: Direction::Rollback,
        sequence: 12,
        fingerprint: grant(1, "a").fingerprint(),
    };
    let path = OsString::from("/nonexistent/.yr-x/.yinz-client-resume-native");
    let mut args = vec![path.clone()];
    args.extend(ticket.entry_args());
    assert_eq!(
        EntryArgs::parse(&args).unwrap(),
        EntryArgs {
            path: PathBuf::from(&path),
            expectation: Some(ticket.clone()),
        }
    );
    assert_eq!(
        EntryArgs::parse(std::slice::from_ref(&path))
            .unwrap()
            .expectation,
        None
    );
    assert!(
        format!("{:#}", EntryArgs::parse(&[]).unwrap_err()).contains("missing client resume path")
    );
    let mutations: [(usize, Option<&str>); 12] = [
        (2, Some("2")),
        (2, Some("01")),
        (1, Some("--native-entries")),
        (3, Some("--native-expected")),
        (4, Some("sideways")),
        (5, Some("0")),
        (5, Some("+12")),
        (5, Some("012")),
        (5, Some("-1")),
        (6, Some(&"A".repeat(64))),
        (6, Some(&"a".repeat(63))),
        (6, None),
    ];
    for (index, replacement) in mutations {
        let mut malformed = args.clone();
        match replacement {
            Some(text) => malformed[index] = text.into(),
            None => {
                malformed.remove(index);
            },
        }
        assert_eq!(
            code(EntryArgs::parse(&malformed)),
            "unsupported-entry",
            "{malformed:?}"
        );
        // The entry refuses before opening anything: the path does not exist.
        let called = std::cell::Cell::new(false);
        let result = entry(
            crate::test_support::test_paths(),
            &malformed,
            Some(NativeCallbacks {
                reopen: Box::new(|_, _| {
                    called.set(true);
                    Ok(0)
                }),
                admit: Box::new(|_, _| {
                    called.set(true);
                    Ok(0)
                }),
            }),
        );
        assert_eq!(code(result), "unsupported-entry");
        assert!(!called.get());
    }
    let mut extra = args.clone();
    extra.push("extra".into());
    assert_eq!(code(EntryArgs::parse(&extra)), "unsupported-entry");
    assert_eq!(
        code(EntryArgs::parse(&[path.clone(), "--native-entry".into()])),
        "unsupported-entry"
    );
}

/// Run the entry with a leased callback, and a reopen callback that must not be called.
fn entry_with_callback(
    args: &[OsString],
    callback: impl FnOnce(NativeInput) -> Result<i32>,
) -> (Result<i32>, bool) {
    let called = std::cell::Cell::new(false);
    let result = entry(
        crate::test_support::test_paths(),
        args,
        Some(NativeCallbacks {
            reopen: Box::new(|_, _| panic!("the unleased reopen callback was called")),
            admit: Box::new(|_, input| {
                called.set(true);
                callback(input)
            }),
        }),
    );
    (result, called.get())
}

/// Run the entry with an unleased reopen callback, and a leased callback that must not be
/// called.
fn entry_with_reopen(
    args: &[OsString],
    callback: impl FnOnce(NativeClaim) -> Result<i32>,
) -> (Result<i32>, bool) {
    let called = std::cell::Cell::new(false);
    let result = entry(
        crate::test_support::test_paths(),
        args,
        Some(NativeCallbacks {
            reopen: Box::new(|_, claim| {
                called.set(true);
                callback(claim)
            }),
            admit: Box::new(|_, _| panic!("the leased callback was called")),
        }),
    );
    (result, called.get())
}

fn leased(record: &BoundRecord, ticket: &AttemptTicket) -> Vec<OsString> {
    let mut args = vec![record.path().into_os_string()];
    args.extend(ticket.entry_args());
    args
}

#[test]
fn native_input_leased_entry_reaches_the_marker_path_for_a_consumed_original() {
    let (_root, mut record) = fresh();
    let forward = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let (result, called) = entry_with_callback(&leased(&record, &forward), |input| {
        assert_eq!(input.role(), Role::Original);
        input.consume().map(|_| 0)
    });
    assert_eq!(result.unwrap(), 0);
    assert!(called);
    let rollback = record
        .authorize(Direction::Rollback, &grant(2, "a"))
        .unwrap();
    let (result, called) = entry_with_callback(&leased(&record, &rollback), |input| {
        assert_eq!(input.role(), Role::Backup);
        assert_eq!(input.binding().role, Role::Backup);
        Ok(5)
    });
    assert_eq!(result.unwrap(), 5);
    assert!(called);

    // An unrelated missing original is a typed failure, not a generic open error.
    let (_root, mut record) = fresh();
    let ticket = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    std::fs::remove_file(record.path()).unwrap();
    let (result, called) = entry_with_callback(&leased(&record, &ticket), |_| Ok(0));
    assert_eq!(code(result), "missing-without-consumption");
    assert!(!called);
}

#[test]
fn native_input_leased_entry_refuses_unleased_and_ansi_bodies_untouched() {
    let unleased = serde_json::to_vec(&NativeEnvelope {
        kind: "native".into(),
        version: NATIVE_RECORD_VERSION,
        state: state(),
    })
    .unwrap();
    let ansi = include_bytes!("fixtures/client-resume-legacy.json").to_vec();
    let v1 = include_bytes!("../../../src/unit/fixtures/client-resume-native-v1.json").to_vec();
    let v2 = include_bytes!("../../../src/unit/fixtures/client-resume-native-v2.json").to_vec();
    for (name, body) in [("v3", unleased), ("ansi", ansi), ("v1", v1), ("v2", v2)] {
        let (_root, mut record) = fresh();
        let ticket = record
            .authorize(Direction::Forward, &grant(1, "a"))
            .unwrap();
        std::fs::write(record.path(), &body).unwrap();
        let before = snapshot(&record);
        let (result, called) = entry_with_callback(&leased(&record, &ticket), |_| Ok(0));
        assert_eq!(code(result), "unsupported-record", "{name}");
        assert!(!called, "{name}");
        assert_eq!(snapshot(&record), before, "{name}");
    }
}

#[test]
fn native_input_unleased_entry_refuses_bound_records_untouched() {
    let (_root, mut record) = fresh();
    record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let before = snapshot(&record);
    let (result, called) = entry_with_callback(&[record.path().into_os_string()], |_| Ok(0));
    let error = result.unwrap_err();
    assert_eq!(input_error(&error).unwrap().code(), "unsupported-record");
    assert!(error
        .to_string()
        .contains("bound native records require a leased entry"));
    assert!(!called);
    // A build without native support refuses both entries the same way.
    assert!(entry(
        crate::test_support::test_paths(),
        &[record.path().into_os_string()],
        None
    )
    .is_err());
    let mut leased_args = vec![record.path().into_os_string()];
    leased_args.extend(
        AttemptTicket {
            direction: Direction::Forward,
            sequence: 1,
            fingerprint: grant(1, "a").fingerprint(),
        }
        .entry_args(),
    );
    assert!(entry(crate::test_support::test_paths(), &leased_args, None)
        .unwrap_err()
        .to_string()
        .contains("does not support native client resume"));
    assert_eq!(snapshot(&record), before);
}

#[test]
fn native_input_v3_is_reopened_only_unleased_and_v1_v2_stay_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&state()).unwrap();
    let path = record.path();
    let body = std::fs::read(&path).unwrap();
    assert!(String::from_utf8_lossy(&body).contains(r#""version":3"#));
    let (result, called) = entry_with_reopen(&[path.clone().into_os_string()], |claim| {
        assert_eq!(claim.decode::<serde_json::Value>().unwrap(), state());
        Ok(3)
    });
    assert_eq!(result.unwrap(), 3);
    assert!(called);
    assert_eq!(std::fs::read(&path).unwrap(), body);

    for version in [1, 2] {
        let fixture = match version {
            1 => include_bytes!("../../../src/unit/fixtures/client-resume-native-v1.json").to_vec(),
            _ => include_bytes!("../../../src/unit/fixtures/client-resume-native-v2.json").to_vec(),
        };
        std::fs::write(&path, &fixture).unwrap();
        let (result, called) = entry_with_reopen(&[path.clone().into_os_string()], |_| Ok(0));
        assert!(result
            .unwrap_err()
            .to_string()
            .contains(&format!("historical native resume v{version}")));
        assert!(!called);
        assert_eq!(std::fs::read(&path).unwrap(), fixture);
    }
}

#[test]
fn native_input_unleased_entry_refuses_symlinks_and_group_readable_records() {
    // The unleased pre-read is shared by ANSI and v3 records and runs before any decoding,
    // with or without native support.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".yinz-client-resume-test");
    let real = directory.path().join("contents");
    std::fs::write(&real, "{}").unwrap();
    symlink(&real, &path).unwrap();
    let args = [path.clone().into_os_string()];
    let (result, called) = entry_with_callback(&args, |_| Ok(0));
    assert!(result.is_err() && !called);
    assert!(entry(crate::test_support::test_paths(), &args, None).is_err());
    assert!(path.is_symlink());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "{}").unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    for native in [false, true] {
        let error = if native {
            entry_with_callback(&args, |_| Ok(0)).0.unwrap_err()
        } else {
            entry(crate::test_support::test_paths(), &args, None).unwrap_err()
        };
        assert!(error.to_string().contains("private"), "{error:#}");
    }
    assert!(path.exists());
}

#[test]
fn native_input_support_report_is_exact() {
    assert_eq!(
        support_report(true).unwrap(),
        r#"{"record":4,"unleased":[3],"attempt":1,"entry":1}"#
    );
    assert!(support_report(false)
        .unwrap_err()
        .to_string()
        .contains("does not support native client resume"));
}

#[test]
fn native_input_exec_refuses_identity_and_stale_tickets_and_keeps_ownership_on_failure() {
    let root = tempfile::tempdir().unwrap();
    // Never executable, so a check that wrongly let exec proceed fails instead of replacing the
    // test process.
    let data = root.path().join("not-executable");
    std::fs::write(&data, "data").unwrap();
    std::fs::set_permissions(&data, Permissions::from_mode(0o600)).unwrap();
    let pinned = PinnedExecutable::open(&data).unwrap();
    let executables = Executables {
        forward: pinned.identity(),
        rollback: ExecutableIdentity::current().unwrap(),
    };
    let records = root.path().join("records");
    std::fs::create_dir(&records).unwrap();
    std::fs::set_permissions(&records, Permissions::from_mode(0o700)).unwrap();
    let mut record =
        BoundRecord::create_in(&records, operation(), client(), executables, &state()).unwrap();
    let stale = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let current = record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    let before = snapshot(&record);
    assert_eq!(
        code(Err::<(), _>(record.exec(&pinned, &stale))),
        "stale-attempt"
    );
    let rollback = record
        .authorize(Direction::Rollback, &grant(3, "a"))
        .unwrap();
    assert_eq!(
        code(Err::<(), _>(record.exec(&pinned, &rollback))),
        "identity-mismatch"
    );
    let superseded = current;
    let current = record
        .authorize(Direction::Forward, &grant(4, "a"))
        .unwrap();
    assert_eq!(current.sequence, superseded.sequence + 2);
    let before_exec = snapshot(&record);
    assert_eq!(
        refusal(Err::<(), _>(record.exec(&pinned, &current))),
        NativeInputError::ExecFailed(nix::libc::EACCES)
    );
    assert_eq!(snapshot(&record), before_exec);
    assert_eq!(
        snapshot(&record).keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    // The support probe cannot run a non-executable file either.
    assert!(pinned.check_support().is_err());

    // A replaced file at the pinned path is an identity mismatch even if its bytes are equal.
    let moved = data.with_file_name("moved");
    std::fs::rename(&data, &moved).unwrap();
    std::fs::copy(&moved, &data).unwrap();
    assert_eq!(
        code(Err::<(), _>(record.exec(&pinned, &current))),
        "identity-mismatch"
    );

    // Ownership stays with the launcher: Drop removes what it verifies.
    let directory = record.path().parent().unwrap().to_owned();
    drop(record);
    assert!(!directory.exists());
}

#[test]
fn native_input_bound_record_ownership_adoption_and_size_limit() {
    let (_root, record) = fresh();
    let path = record.path();
    let directory = path.parent().unwrap().to_owned();
    let adopted = BoundRecord::adopt(&path, operation(), client()).unwrap();
    drop(adopted);
    assert!(path.exists());
    assert_eq!(
        code(BoundRecord::adopt(
            &path,
            uuid::Uuid::from_u128(9),
            client()
        )),
        "binding-mismatch"
    );
    assert_eq!(
        code(BoundRecord::adopt(&path, operation(), ClientId::new(8))),
        "binding-mismatch"
    );
    let outcome = record.discard();
    assert!(outcome.complete());
    assert_eq!(outcome.original, EntryOutcome::Removed);
    assert_eq!(outcome.backup, EntryOutcome::Removed);
    assert_eq!(outcome.attempt, EntryOutcome::Absent);
    assert!(!directory.exists());

    let (_root, record) = fresh();
    let path = record.hand_off();
    assert!(path.exists());
    assert!(discard_unclaimed(&path).unwrap().complete());

    let root = tempfile::tempdir().unwrap();
    let large = "x".repeat(MAX_RESUME_BYTES);
    let error = BoundRecord::create_in(root.path(), operation(), client(), here(), &large)
        .err()
        .unwrap();
    assert!(error.is::<RecordTooLarge>());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    assert!(
        BoundRecord::create_in(root.path(), uuid::Uuid::nil(), client(), here(), &state()).is_err()
    );
}

#[test]
fn native_input_marker_republish_skips_the_attempt_that_wrote_it() {
    // The attempt that wrote the marker relaunches before any newer authorize: the marker
    // already names it, so consumption only finishes the unlink.
    let (_root, mut record) = fresh();
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    let original = FileId::of(&record.path().metadata().unwrap());
    write_marker(&record, &first, original);
    let marker = entry_path(&record, Entry::Marker);
    let (inode, bytes) = (
        marker.metadata().unwrap().ino(),
        std::fs::read(&marker).unwrap(),
    );
    drop(
        open_input(&record.path(), &first)
            .unwrap()
            .consume()
            .unwrap(),
    );
    assert!(!record.path().exists());
    assert_eq!(marker.metadata().unwrap().ino(), inode);
    assert_eq!(std::fs::read(&marker).unwrap(), bytes);
    assert_eq!(
        code(open_input(&record.path(), &first)),
        "already-consumed-by-attempt"
    );
}

#[test]
fn native_input_entry_failure_report_carries_a_stable_code_line() {
    let typed = anyhow::Error::new(NativeInputError::Busy(Entry::Backup))
        .context("claim native resume input");
    assert_eq!(
        entry_failure_report(&typed),
        "Error: claim native resume input: native resume backup is claimed by another launch\n\
         code=busy"
    );
    let untyped = anyhow!("invalid client resume file name");
    assert_eq!(
        entry_failure_report(&untyped),
        "Error: invalid client resume file name"
    );
    // Through the entry: an already-consumed relaunch reports its retry class.
    let (_root, mut record) = fresh();
    let forward = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    drop(
        open_input(&record.path(), &forward)
            .unwrap()
            .consume()
            .unwrap(),
    );
    let (result, called) = entry_with_callback(&leased(&record, &forward), |_| Ok(0));
    assert!(!called);
    let report = entry_failure_report(&result.unwrap_err());
    assert_eq!(
        report.lines().last(),
        Some("code=already-consumed-by-attempt"),
        "{report}"
    );
}

#[test]
fn native_input_check_support_reports_why_an_executable_is_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let probe = |name: &str, body: &str| -> NativeInputError {
        let path = root.path().join(name);
        yinz_test_support::write_warm_script(&path, body);
        refusal(PinnedExecutable::open(&path).unwrap().check_support())
    };
    let report = |error: NativeInputError| match error {
        NativeInputError::UnsupportedExecutable(report) => report,
        other => panic!("expected an unsupported executable, got {other:?}"),
    };

    // An executable that predates the probe rejects the flag, as clap does.
    let older = report(probe(
        "older",
        "echo \"error: unexpected argument '$1' found\" >&2\nexit 2",
    ));
    assert_eq!((older.exit_code, older.signal), (Some(2), None));
    assert_eq!(older.stdout, "");
    assert_eq!(
        older.stderr,
        "error: unexpected argument '--native-resume-support' found\n"
    );

    // A build without native resume.
    let plain = probe(
        "plain",
        "echo 'Error: this build does not support native client resume' >&2\nexit 1",
    );
    assert_eq!(plain.code(), "unsupported-executable");
    assert!(plain.to_string().contains("exit status 1"), "{plain}");
    assert!(
        plain
            .to_string()
            .contains("this build does not support native client resume"),
        "{plain}"
    );

    // Another record or entry revision answers successfully with a different report.
    let newer = report(probe(
        "newer",
        r#"echo '{"record":5,"unleased":[3,4],"attempt":1,"entry":2}'"#,
    ));
    assert_eq!(newer.exit_code, Some(0));
    assert_eq!(
        newer.stdout,
        "{\"record\":5,\"unleased\":[3,4],\"attempt\":1,\"entry\":2}\n"
    );

    // A probe that crashed.
    let crashed = report(probe("crashed", "kill -KILL $$"));
    assert_eq!(
        (crashed.exit_code, crashed.signal),
        (None, Some(nix::libc::SIGKILL))
    );

    // Output is bounded.
    let noisy = report(probe(
        "noisy",
        "head -c 10000 /dev/zero | tr '\\0' x\nexit 3",
    ));
    assert_eq!(noisy.stdout.len(), PROBE_OUTPUT_LIMIT + "...".len());

    // The exact report passes.
    let exact = root.path().join("exact");
    yinz_test_support::write_warm_script(
        &exact,
        &format!("echo '{}'", support_report(true).unwrap()),
    );
    PinnedExecutable::open(&exact)
        .unwrap()
        .check_support()
        .unwrap();
}

/// #333's lease launchers probe both images for the publisher lease exactly, as for native
/// input; any other answer is UnsupportedPublisher and nothing is released.
#[test]
fn native_input_publisher_lease_probe_is_exact() {
    let root = tempfile::tempdir().unwrap();
    let probe = |name: &str, body: &str| -> Result<()> {
        let path = root.path().join(name);
        yinz_test_support::write_warm_script(&path, body);
        PinnedExecutable::open(&path)
            .unwrap()
            .check_publisher_lease_support()
    };
    let unsupported = |result: Result<()>| match refusal(result) {
        NativeInputError::UnsupportedPublisher(report) => report,
        other => panic!("expected an unsupported publisher, got {other:?}"),
    };
    let older = unsupported(probe(
        "older",
        "echo \"error: unexpected argument '$1' found\" >&2\nexit 2",
    ));
    assert_eq!(older.exit_code, Some(2));
    assert_eq!(
        older.stderr,
        "error: unexpected argument '--native-clipboard-publisher-support' found\n"
    );
    let plain = probe(
        "plain",
        "echo 'Error: this build does not support the native clipboard publisher lease' >&2\nexit 1",
    );
    let report = entry_failure_report(plain.as_ref().unwrap_err());
    assert_eq!(
        report.lines().last(),
        Some("code=unsupported-publisher"),
        "{report}"
    );
    assert_eq!(refusal(plain).code(), "unsupported-publisher");
    let newer = unsupported(probe("newer", r#"echo '{"publisher_lease":2}'"#));
    assert_eq!(newer.stdout, "{\"publisher_lease\":2}\n");
    // The native-input report is not a publisher report.
    unsupported(probe(
        "input-only",
        &format!("echo '{}'", support_report(true).unwrap()),
    ));
    assert!(publisher_support_report(false).is_err());
    let exact = publisher_support_report(true).unwrap();
    assert_eq!(exact, "{\"publisher_lease\":1}");
    probe("exact", &format!("echo '{exact}'")).unwrap();
}

/// #260's remote-window launchers probe the forward image for remote-target records exactly;
/// any other answer is UnsupportedRemoteTarget, before the window detaches.
#[test]
fn native_input_remote_target_probe_is_exact() {
    let root = tempfile::tempdir().unwrap();
    let probe = |name: &str, body: &str| -> Result<()> {
        let path = root.path().join(name);
        yinz_test_support::write_warm_script(&path, body);
        PinnedExecutable::open(&path)
            .unwrap()
            .check_remote_target_support()
    };
    let unsupported = |result: Result<()>| match refusal(result) {
        NativeInputError::UnsupportedRemoteTarget(report) => report,
        other => panic!("expected an unsupported remote target, got {other:?}"),
    };
    let older = unsupported(probe(
        "older",
        "echo \"error: unexpected argument '$1' found\" >&2\nexit 2",
    ));
    assert_eq!(older.exit_code, Some(2));
    assert_eq!(
        older.stderr,
        "error: unexpected argument '--native-remote-target-support' found\n"
    );
    let plain = probe(
        "plain",
        "echo 'Error: this build does not support native resume against a remote target' >&2\nexit 1",
    );
    let report = entry_failure_report(plain.as_ref().unwrap_err());
    assert_eq!(
        report.lines().last(),
        Some("code=unsupported-remote-target"),
        "{report}"
    );
    assert_eq!(refusal(plain).code(), "unsupported-remote-target");
    let newer = unsupported(probe("newer", r#"echo '{"remote_target":2}'"#));
    assert_eq!(newer.stdout, "{\"remote_target\":2}\n");
    // Neither the native-input nor the publisher report is a remote-target report.
    unsupported(probe(
        "input-only",
        &format!("echo '{}'", support_report(true).unwrap()),
    ));
    unsupported(probe(
        "publisher-only",
        &format!("echo '{}'", publisher_support_report(true).unwrap()),
    ));
    assert!(remote_target_support_report(false).is_err());
    let exact = remote_target_support_report(true).unwrap();
    assert_eq!(exact, "{\"remote_target\":1}");
    probe("exact", &format!("echo '{exact}'")).unwrap();
}

/// The publisher's read-only view of #361's current attempt: no lock, no claim.
#[test]
fn native_input_attempt_watch_follows_the_current_attempt() {
    let (_root, mut record) = fresh();
    let watch = AttemptWatch::open(&record.path(), operation(), client()).unwrap();
    assert_eq!(watch.executables(), record.executables());
    assert_eq!(watch.current().unwrap(), None);
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    assert_eq!(watch.current().unwrap(), Some(first.clone()));
    // A live holder does not block the watch.
    let input = open_input(&record.path(), &first).unwrap();
    assert_eq!(watch.current().unwrap(), Some(first.clone()));
    let second = record
        .authorize(Direction::Rollback, &grant(2, "a"))
        .unwrap();
    assert_ne!(first, second);
    assert_eq!(watch.current().unwrap(), Some(second));
    drop(input);
    assert!(AttemptWatch::open(&record.path(), operation(), ClientId::new(8)).is_err());
    assert!(AttemptWatch::open(&record.path(), uuid::Uuid::from_u128(1), client()).is_err());
}

#[test]
fn bound_record_wait_unclaimed_waits_for_a_superseded_holder() {
    let (_root, mut record) = fresh();
    let first = record
        .authorize(Direction::Forward, &grant(1, "a"))
        .unwrap();
    record
        .wait_unclaimed(std::time::Instant::now())
        .expect("an unclaimed record needs no wait");
    let held = open_input(&record.path(), &first).unwrap();
    let before = snapshot(&record);
    assert_eq!(
        refusal(
            record.wait_unclaimed(std::time::Instant::now() + std::time::Duration::from_millis(30))
        ),
        NativeInputError::Busy(Entry::Original)
    );
    // A newer attempt fences the holder; it relinquishes once it observes the fence.
    record
        .authorize(Direction::Forward, &grant(2, "a"))
        .unwrap();
    assert!(!held.authority_current().unwrap());
    let relinquish = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        held.relinquish()
    });
    record
        .wait_unclaimed(std::time::Instant::now() + std::time::Duration::from_secs(10))
        .unwrap();
    relinquish.join().unwrap();
    // Probing never changed an entry.
    let after = snapshot(&record);
    assert_eq!(
        after.get(ORIGINAL_FILE),
        before.get(ORIGINAL_FILE),
        "the original is untouched"
    );
    assert_eq!(after.get(BACKUP_FILE), before.get(BACKUP_FILE));
}
