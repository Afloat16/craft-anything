//! A follow-up waiting for a build slot: the person's words, original request time, copied
//! attachments and identities of waiting notes it already carries. Restarting uses the current
//! builder, mode and limits, and never starts a run by itself.

use super::{RequestDisplay, RunOptions, Workspace, notes};
use craft_anything_engine::versioned;
use craft_anything_evidence::{ErrorCode, ToolError};
use craft_anything_platform::fs::{read_file_capped, write_atomic};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FILE: &str = "inbox/queued-request.json";
const LOCK: &str = "inbox/queued-request.lock";
const STARTED: &str = "inbox/queued-request-starts";
const VERSION: u32 = 4;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const STEPS: &[versioned::Step<Value>] = &[v1_to_v2, v2_to_v3, v3_to_v4];
const _: () = assert!(1 + STEPS.len() == VERSION as usize);

fn v1_to_v2(doc: &mut Value) -> Result<(), String> {
    let doc = doc.as_object_mut().ok_or("the queued request is not an object")?;
    if doc.contains_key("carried_notes") {
        return Err("version 1 did not record carried notes".into());
    }
    // Older requests had no proof that a waiting note was included; keep those notes.
    doc.insert("carried_notes".into(), serde_json::json!([]));
    doc.insert("version".into(), Value::from(2));
    Ok(())
}

fn v2_to_v3(doc: &mut Value) -> Result<(), String> {
    let doc = doc.as_object_mut().ok_or("the queued request is not an object")?;
    if doc.contains_key("asked") {
        return Err("version 2 did not record the request time".into());
    }
    // Its original time is unknown. Restarting or copying the file must not make this older
    // request new enough to clear a later Ghidra stop.
    doc.insert("asked".into(), serde_json::to_value(UNIX_EPOCH).map_err(|e| e.to_string())?);
    doc.insert("version".into(), Value::from(3));
    Ok(())
}

fn v3_to_v4(doc: &mut Value) -> Result<(), String> {
    let doc = doc.as_object_mut().ok_or("the queued request is not an object")?;
    if doc.contains_key("feed_display") {
        return Err("version 3 did not record a feed display override".into());
    }
    doc.insert("feed_display".into(), Value::Null);
    doc.insert("version".into(), Value::from(4));
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct QueuedRequest {
    version: u32,
    message: String,
    asked: SystemTime,
    shown: Option<String>,
    #[serde(default)]
    shown_pictures: Vec<PathBuf>,
    #[serde(default)]
    feed_display: Option<RequestDisplay>,
    #[serde(default)]
    carried_notes: Vec<notes::Carried>,
}

impl QueuedRequest {
    pub(super) fn from_options(opts: &RunOptions) -> Option<Self> {
        let message = opts.message.as_ref().filter(|m| !m.trim().is_empty())?;
        Some(Self {
            version: VERSION,
            message: message.clone(),
            asked: opts.asked,
            shown: opts.shown.clone(),
            shown_pictures: opts.shown_pictures.clone(),
            feed_display: opts.feed_display.clone(),
            carried_notes: opts.carried_notes.clone(),
        })
    }
}

fn unreadable(reason: impl std::fmt::Display) -> ToolError {
    ToolError::invalid(format!("Couldn't read the queued request ({reason}); it is left unchanged."))
        .with_remediation(format!("Keep a copy of {FILE} and repair it before starting another build."))
}

fn load(ws: &Workspace) -> Result<Option<QueuedRequest>, ToolError> {
    let identity = ws.identity()?;
    identity.check_read(&ws.root)?;
    let path = ws.root.join(FILE);
    let bytes = match read_file_capped(&path, MAX_BYTES) {
        Ok(bytes) => bytes,
        // A dangling link also reads as not found. Only an absent path can be replaced without
        // losing a saved request or the person's link to it.
        Err(e) if e.code == ErrorCode::NotFound && std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
            return Ok(None);
        }
        Err(e) => return Err(unreadable(e.message)),
    };
    identity.check_read(&ws.root)?;
    let mut doc: Value = serde_json::from_slice(&bytes).map_err(unreadable)?;
    let found = doc.get("version").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| unreadable("invalid version"))?;
    if found > VERSION {
        return Err(ToolError::unsupported("The queued request was saved by a newer Craft Anything and is left unchanged.")
            .with_remediation("Update Craft Anything before continuing this request."));
    }
    versioned::upgrade(&mut doc, found, 1, STEPS).map_err(unreadable)?;
    let saved: QueuedRequest = serde_json::from_value(doc).map_err(unreadable)?;
    if saved.message.trim().is_empty() {
        return Err(unreadable("the request has no words"));
    }
    Ok(Some(saved))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartReceipt {
    version: u32,
    snapshot: String,
}

fn snapshot(saved: &QueuedRequest) -> Result<String, ToolError> {
    let value = serde_json::to_value(saved).map_err(|error| ToolError::internal(error.to_string()))?;
    Ok(craft_anything_evidence::sha256_hex(craft_anything_evidence::canonical_json(&value).as_bytes()))
}

fn receipt_path(ws: &Workspace, saved: &QueuedRequest) -> Result<PathBuf, ToolError> {
    Ok(ws.root.join(STARTED).join(format!("{}.json", snapshot(saved)?)))
}

fn has_started(ws: &Workspace, saved: &QueuedRequest) -> Result<bool, ToolError> {
    let identity = ws.identity()?;
    identity.check_read(&ws.root)?;
    match std::fs::symlink_metadata(ws.root.join(STARTED)) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(unreadable("its start receipts are not in a regular directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            identity.check_read(&ws.root)?;
            return Ok(false);
        }
        Err(error) => return Err(unreadable(format!("its start receipt directory could not be read: {error}"))),
    }
    let path = receipt_path(ws, saved)?;
    let bytes = match read_file_capped(&path, 4096) {
        Ok(bytes) => bytes,
        Err(error)
            if error.code == ErrorCode::NotFound && std::fs::symlink_metadata(&path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            identity.check_read(&ws.root)?;
            return Ok(false);
        }
        Err(error) => return Err(unreadable(format!("its start receipt could not be read: {}", error.message))),
    };
    identity.check_read(&ws.root)?;
    let receipt: StartReceipt = serde_json::from_slice(&bytes).map_err(unreadable)?;
    if receipt.version != 1 {
        return Err(ToolError::unsupported("The queued request's start receipt uses an unsupported version and is left unchanged.")
            .with_remediation("Update Craft Anything before continuing this request."));
    }
    if receipt.snapshot != snapshot(saved)? {
        return Err(unreadable("its start receipt names another request"));
    }
    Ok(true)
}

fn regular_directory(path: &std::path::Path) -> Result<(), ToolError> {
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(ToolError::io(path.display(), error)),
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| ToolError::io(path.display(), error))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(ToolError::invalid(format!("{} is not a regular queued-request directory.", path.display())));
    }
    Ok(())
}

/// A shared lifecycle reservation excludes copy/delete; this stable lock also serializes
/// queue writers in different windows. Never remove or replace the coordination file.
fn with_request_lock<T>(ws: &Workspace, action: impl FnOnce() -> Result<T, ToolError>) -> Result<T, ToolError> {
    let _project = ws.reserve()?;
    regular_directory(&ws.inbox_dir())?;
    let path = ws.root.join(LOCK);
    let file = craft_anything_platform::fs::open_lock_file(&path, true)?;
    let since = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if since.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(ToolError::new(ErrorCode::TimedOut, "Another window is updating this project's queued request.")
                    .with_remediation("Keep the request and retry after that update finishes."));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(ToolError::io(path.display(), error)),
        }
    }
    action()
}

/// Check the current backup without replacing a queued run's options or cleanup identity.
/// An absent record is fine; malformed, newer or unreadable records still stop a start.
pub(super) fn validate(ws: &Workspace) -> Result<(), ToolError> {
    if let Some(saved) = load(ws)? {
        has_started(ws, &saved)?;
    }
    Ok(())
}

/// Restore before deciding whether the run needs Study or a queued build slot. A new explicit
/// message takes precedence, but an unreadable older request is never silently discarded.
pub(super) fn restore(ws: &Workspace, opts: &mut RunOptions) -> Result<Option<QueuedRequest>, ToolError> {
    let saved = load(ws)?;
    if let Some(saved) = &saved
        && has_started(ws, saved)?
    {
        // A cleanup delayed by copying does not turn a started request back into a queue.
        // Do not return this old snapshot to a genuinely new explicit request either.
        return Ok(None);
    }
    if opts.message.is_none()
        && let Some(saved) = &saved
    {
        opts.message = Some(saved.message.clone());
        opts.asked = saved.asked;
        opts.shown.clone_from(&saved.shown);
        opts.shown_pictures.clone_from(&saved.shown_pictures);
        opts.feed_display.clone_from(&saved.feed_display);
        opts.carried_notes.clone_from(&saved.carried_notes);
    }
    Ok(saved)
}

pub(super) fn save(ws: &Workspace, opts: &RunOptions) -> Result<(), ToolError> {
    let Some(saved) = QueuedRequest::from_options(opts) else { return Ok(()) };
    let bytes = serde_json::to_vec(&saved).map_err(|e| ToolError::internal(e.to_string()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ToolError::new(ErrorCode::OverLimit, "The queued request is too large to keep.")
            .with_remediation("Shorten the request or attach its material as files."));
    }
    with_request_lock(ws, || {
        // A newer or broken record may have appeared since the caller read it.
        validate(ws)?;
        if has_started(ws, &saved)? {
            return Err(already_started());
        }
        write_atomic(&ws.root.join(FILE), &bytes)
    })
}

fn already_started() -> ToolError {
    ToolError::new(ErrorCode::FileChanged, "This saved request has already started in another run.")
        .with_remediation("Read that run's conversation before sending a new request.")
}

/// Claim the exact saved snapshot durably before a starter can launch its worker. A receipt
/// survives successful cleanup, so a second reader of the old snapshot cannot start it again.
/// A later snapshot remains independent, including when an older in-memory queue starts first.
pub(super) fn start<T>(ws: &Workspace, saved: Option<&QueuedRequest>, starter: impl FnOnce() -> Result<T, ToolError>) -> Result<T, ToolError> {
    let Some(saved) = saved else { return starter() };
    with_request_lock(ws, || {
        validate(ws)?;
        if has_started(ws, saved)? {
            return Err(already_started());
        }
        regular_directory(&ws.root.join(STARTED))?;
        let receipt = StartReceipt { version: 1, snapshot: snapshot(saved)? };
        let bytes = serde_json::to_vec(&receipt).map_err(|error| ToolError::internal(error.to_string()))?;
        write_atomic(&receipt_path(ws, saved)?, &bytes)
    })?;
    match starter() {
        Ok(run) => {
            finished(ws, saved);
            Ok(run)
        }
        Err(mut error) => {
            let restored = with_request_lock(ws, || {
                if has_started(ws, saved)? {
                    let path = receipt_path(ws, saved)?;
                    std::fs::remove_file(&path).map_err(|error| ToolError::io(path.display(), error))?;
                }
                Ok(())
            });
            if let Err(restore) = restored {
                error.message = format!(
                    "{} The saved request's start marker could not be removed, so it will not be offered automatically: {}",
                    error.message, restore.message
                );
                error.remediation =
                    Some("Keep the saved request and check its start receipt after the project operation or storage problem is resolved.".into());
            }
            Err(error)
        }
    }
}

/// The durable start receipt already prevents replay. Cleanup can be delayed without changing
/// that guarantee, and a comparison under the queue lock cannot remove a later request.
fn finished(ws: &Workspace, saved: &QueuedRequest) {
    let remove = with_request_lock(ws, || {
        if load(ws)?.as_ref() == Some(saved) {
            let path = ws.root.join(FILE);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ToolError::io(path.display(), e)),
            }
        }
        Ok(())
    });
    if let Err(e) = remove {
        log::warn!("The build started, but its queued backup couldn't be cleared. Its start receipt prevents automatic replay: {}", e.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_anything_engine::workspace::TargetRef;

    fn project() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::create(dir.path(), "queued", "A notes app", TargetRef::None).unwrap();
        (dir, ws)
    }

    fn request(message: &str) -> RunOptions {
        RunOptions { message: Some(message.into()), ..Default::default() }
    }

    #[test]
    fn a_literal_v1_record_restores_words_and_pictures_without_old_run_settings() {
        let (_dir, ws) = project();
        std::fs::create_dir_all(ws.inbox_dir()).unwrap();
        std::fs::write(ws.root.join(FILE), br#"{"version":1,"message":"Add a search box","shown":"Add search","shown_pictures":["attachments/search.png"]}"#)
            .unwrap();
        let mut opts = RunOptions { backend: Some("Current builder".into()), max_rounds: 2, clean_room: Some(true), ..Default::default() };
        restore(&ws, &mut opts).unwrap();
        assert_eq!(opts.message.as_deref(), Some("Add a search box"));
        assert_eq!(opts.shown.as_deref(), Some("Add search"));
        assert_eq!(opts.shown_pictures, [PathBuf::from("attachments/search.png")]);
        assert_eq!(opts.backend.as_deref(), Some("Current builder"));
        assert_eq!(opts.max_rounds, 2);
        assert_eq!(opts.clean_room, Some(true));
        assert!(opts.carried_notes.is_empty(), "a version-1 request proves no waiting notes were carried");
    }

    #[test]
    fn a_saved_request_restores_its_carried_note_identities() {
        let (_dir, ws) = project();
        let asked = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(1_234_567_890);
        let note = notes::Carried {
            id: 7,
            note: notes::Left {
                text: "Add a search box".into(),
                shown: "Add search".into(),
                pictures: vec![PathBuf::from("attachments/search.png")],
                added: Some(asked),
            },
        };
        let opts = RunOptions { carried_notes: vec![note.clone()], asked, ..request("Add a search box") };
        save(&ws, &opts).unwrap();
        let mut restored = RunOptions::default();
        restore(&Workspace::open(&ws.root).unwrap(), &mut restored).unwrap();
        assert_eq!(restored.carried_notes, [note]);
        assert_eq!(restored.message, opts.message);
        assert_eq!(restored.asked, asked, "the queued request keeps its original time, including subsecond precision");
        assert_eq!(load(&ws).unwrap().unwrap().version, VERSION);
    }

    #[test]
    fn older_requests_without_a_time_do_not_clear_a_later_stop() {
        use craft_anything_engine::tools::deep;
        for bytes in [
            r#"{"version":1,"message":"Old request","shown":null,"shown_pictures":[]}"#,
            r#"{"version":2,"message":"Old request","shown":null,"shown_pictures":[],"carried_notes":[]}"#,
        ] {
            let (_dir, ws) = project();
            std::fs::create_dir_all(ws.inbox_dir()).unwrap();
            let path = ws.root.join(FILE);
            std::fs::write(&path, bytes).unwrap();
            let root = ws.root.clone();
            drop(ws);
            deep::stop_for(&root).unwrap();
            let marker = std::fs::read(root.join(deep::STOPPED)).unwrap();
            let ws = Workspace::open(&root).unwrap();
            let after_stop = std::time::SystemTime::now() + std::time::Duration::from_secs(1);
            let mut restored = RunOptions { asked: after_stop, ..Default::default() };

            restore(&ws, &mut restored).unwrap();
            deep::resume_for(&root, restored.asked).unwrap();

            assert!(deep::stopped(&root), "an unknown original time must not become a new request after restart");
            assert_eq!(std::fs::read(root.join(deep::STOPPED)).unwrap(), marker);
            assert_eq!(restored.message.as_deref(), Some("Old request"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes, "migration on read does not consume or rewrite the backup");

            let mut fresh = RunOptions { asked: after_stop, ..request("A genuinely new request") };
            restore(&ws, &mut fresh).unwrap();
            deep::resume_for(&root, fresh.asked).unwrap();
            assert!(!deep::stopped(&root), "a new explicit request still supersedes the earlier stop");
            assert_eq!(fresh.message.as_deref(), Some("A genuinely new request"));
            assert_eq!(fresh.asked, after_stop);
        }
    }

    #[test]
    fn an_explicit_new_request_wins_but_failed_starts_leave_the_backup() {
        let (_dir, ws) = project();
        save(&ws, &request("Earlier request")).unwrap();
        let before = std::fs::read(ws.root.join(FILE)).unwrap();
        let mut opts = request("New request");
        let saved = restore(&ws, &mut opts).unwrap();
        assert_eq!(opts.message.as_deref(), Some("New request"));
        assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before, "reading is not consumption");
        start(&ws, saved.as_ref(), || Ok(())).unwrap();
        assert!(!ws.root.join(FILE).exists(), "a successful explicit replacement retires the old request");
    }

    #[test]
    fn finishing_an_older_start_keeps_a_later_request() {
        for during_start in [false, true] {
            for fails in [false, true] {
                let (_dir, ws) = project();
                save(&ws, &request("Earlier request")).unwrap();
                let saved = restore(&ws, &mut RunOptions::default()).unwrap();
                if !during_start {
                    save(&ws, &request("Later request")).unwrap();
                }
                let result: Result<(), _> = start(&ws, saved.as_ref(), || {
                    if during_start {
                        save(&ws, &request("Later request")).unwrap();
                    }
                    if fails { Err(ToolError::invalid("The starter refused.")) } else { Ok(()) }
                });
                assert_eq!(result.is_err(), fails);
                let mut next = RunOptions::default();
                restore(&ws, &mut next).unwrap();
                assert_eq!(next.message.as_deref(), Some("Later request"), "neither success cleanup nor failure rollback may remove the later snapshot");
            }
        }
    }

    #[test]
    fn a_copy_delaying_cleanup_cannot_make_a_started_request_replayable() {
        let (_dir, ws) = project();
        save(&ws, &request("Start only once")).unwrap();
        let saved = restore(&ws, &mut RunOptions::default()).unwrap().unwrap();
        let before = std::fs::read(ws.root.join(FILE)).unwrap();
        let mut copy = None;

        start(&ws, Some(&saved), || {
            copy = Some(ws.identity().unwrap().reserve_exclusive().unwrap());
            Ok(())
        })
        .unwrap();

        assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before, "the copy held off cleanup after the starter succeeded");
        drop(copy);
        let mut restored = RunOptions::default();
        assert!(restore(&ws, &mut restored).unwrap().is_none());
        assert!(restored.message.is_none(), "a residual backup is not a second queued request");
        assert_eq!(start::<()>(&ws, Some(&saved), || panic!("the stale reader cannot start twice")).unwrap_err().code, ErrorCode::FileChanged);
        let mut fresh = request("A genuinely new explicit request");
        assert!(restore(&ws, &mut fresh).unwrap().is_none(), "the old receipt does not claim the new explicit request");
        start(&ws, None, || Ok(())).unwrap();
        save(&ws, &fresh).unwrap();
        let mut next = RunOptions::default();
        restore(&ws, &mut next).unwrap();
        assert_eq!(next.message, fresh.message);
    }

    #[test]
    fn two_readers_of_one_saved_snapshot_start_it_once() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let (_dir, ws) = project();
        save(&ws, &request("One saved request")).unwrap();
        let saved = restore(&ws, &mut RunOptions::default()).unwrap().unwrap();
        let ready = Arc::new(Barrier::new(2));
        let starts = Arc::new(AtomicUsize::new(0));
        let results = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..2)
                .map(|_| {
                    let ready = ready.clone();
                    let starts = starts.clone();
                    let saved = &saved;
                    let ws = &ws;
                    scope.spawn(move || {
                        ready.wait();
                        start(ws, Some(saved), || {
                            starts.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                    })
                })
                .collect();
            workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.into_iter().find_map(Result::err).unwrap().code, ErrorCode::FileChanged);
        assert!(!ws.root.join(FILE).exists());
        assert_eq!(start::<()>(&ws, Some(&saved), || panic!("cleanup cannot reopen the old claim")).unwrap_err().code, ErrorCode::FileChanged);
    }

    #[test]
    fn a_confirmed_start_failure_restores_its_snapshot_or_reports_the_retained_marker() {
        for blocked in [false, true] {
            let (_dir, ws) = project();
            save(&ws, &request("Keep the refused start")).unwrap();
            let saved = restore(&ws, &mut RunOptions::default()).unwrap().unwrap();
            let before = std::fs::read(ws.root.join(FILE)).unwrap();
            let mut copy = None;
            let result: Result<(), _> = start(&ws, Some(&saved), || {
                if blocked {
                    copy = Some(ws.identity().unwrap().reserve_exclusive().unwrap());
                }
                Err(ToolError::new(ErrorCode::ProgramFailed, "The starter refused this request."))
            });
            let error = result.unwrap_err();
            drop(copy);
            assert_eq!(error.code, ErrorCode::ProgramFailed);
            assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before);
            let mut next = RunOptions::default();
            let restored = restore(&ws, &mut next).unwrap();
            if blocked {
                assert!(error.message.contains("start marker could not be removed"), "{}", error.message);
                assert!(error.remediation.as_deref().unwrap().contains("start receipt"));
                assert!(restored.is_none() && next.message.is_none(), "an uncertain rollback remains fail-closed");
            } else {
                assert_eq!(error.message, "The starter refused this request.");
                assert_eq!(restored, Some(saved.clone()));
                assert_eq!(next.message.as_deref(), Some("Keep the refused start"));
                start(&ws, Some(&saved), || Ok(())).unwrap();
            }
        }
    }

    #[test]
    fn unreadable_start_receipts_block_replay_and_replacement() {
        for receipt in ["{broken", r#"{"version":2,"snapshot":"unknown"}"#, r#"{"version":1,"snapshot":"another request"}"#] {
            let (_dir, ws) = project();
            save(&ws, &request("Preserve the original snapshot")).unwrap();
            let saved = restore(&ws, &mut RunOptions::default()).unwrap().unwrap();
            let before = std::fs::read(ws.root.join(FILE)).unwrap();
            regular_directory(&ws.root.join(STARTED)).unwrap();
            let path = receipt_path(&ws, &saved).unwrap();
            std::fs::write(&path, receipt).unwrap();
            assert!(restore(&ws, &mut RunOptions::default()).is_err());
            assert!(save(&ws, &request("A different new snapshot")).is_err());
            assert!(start::<()>(&ws, Some(&saved), || panic!("an unknown receipt cannot be treated as absent")).is_err());
            assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), receipt);
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            assert!(restore(&ws, &mut RunOptions::default()).is_err());
            assert!(save(&ws, &request("Do not replace a non-file receipt")).is_err());
            assert!(path.is_dir());
        }

        let (_dir, ws) = project();
        save(&ws, &request("Keep the original request beside an invalid receipt directory")).unwrap();
        let saved = restore(&ws, &mut RunOptions::default()).unwrap().unwrap();
        let before = std::fs::read(ws.root.join(FILE)).unwrap();
        let directory = ws.root.join(STARTED);
        let refuses = || {
            assert!(restore(&ws, &mut RunOptions::default()).is_err());
            assert!(save(&ws, &request("Do not discard the original request")).is_err());
            assert!(start::<()>(&ws, Some(&saved), || panic!("an invalid receipt directory cannot permit a start")).is_err());
            assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before);
        };
        std::fs::write(&directory, "Preserve the non-directory").unwrap();
        refuses();
        assert_eq!(std::fs::read_to_string(&directory).unwrap(), "Preserve the non-directory");
        #[cfg(unix)]
        {
            std::fs::remove_file(&directory).unwrap();
            for exists in [false, true] {
                let target = ws.root.join(if exists { "other-receipts" } else { "missing-receipts" });
                if exists {
                    std::fs::create_dir(&target).unwrap();
                }
                std::os::unix::fs::symlink(&target, &directory).unwrap();
                refuses();
                assert_eq!(std::fs::read_link(&directory).unwrap(), target);
                std::fs::remove_file(&directory).unwrap();
            }
        }
    }

    #[test]
    fn bad_or_newer_records_are_left_unchanged_even_with_an_explicit_request() {
        let (_dir, ws) = project();
        std::fs::create_dir_all(ws.inbox_dir()).unwrap();
        for bytes in [
            "{unfinished",
            r#"{"message":"No version"}"#,
            r#"{"version":0,"message":"No such old format"}"#,
            r#"{"version":5,"message":"Keep the newer data","future":true}"#,
            r#"{"version":1,"message":"Known format","unexpected":true}"#,
            r#"{"version":1,"message":"   "}"#,
            r#"{"version":1,"message":12}"#,
            r#"{"version":2,"message":"No time in this format","asked":{"secs_since_epoch":1,"nanos_since_epoch":0}}"#,
            r#"{"version":3,"message":"Missing request time"}"#,
            r#"{"version":3,"message":"Invalid request time","asked":null}"#,
            r#"{"version":3,"message":"Invalid request time","asked":{"secs_since_epoch":-1,"nanos_since_epoch":0}}"#,
            r#"{"version":3,"message":"No display override in this format","asked":{"secs_since_epoch":1,"nanos_since_epoch":0},"feed_display":null}"#,
        ] {
            std::fs::write(ws.root.join(FILE), bytes).unwrap();
            let mut opts = request("Do not replace unreadable words");
            assert!(restore(&ws, &mut opts).is_err(), "{bytes}");
            assert!(save(&ws, &opts).is_err(), "{bytes}");
            assert_eq!(std::fs::read_to_string(ws.root.join(FILE)).unwrap(), bytes);
        }
    }

    #[test]
    fn oversized_and_non_file_records_are_not_replaced() {
        let (_dir, ws) = project();
        save(&ws, &request("Keep me")).unwrap();
        let before = std::fs::read(ws.root.join(FILE)).unwrap();
        let oversized = request(&"x".repeat(MAX_BYTES as usize));
        assert_eq!(save(&ws, &oversized).unwrap_err().code, ErrorCode::OverLimit);
        assert_eq!(std::fs::read(ws.root.join(FILE)).unwrap(), before);
        std::fs::write(ws.root.join(FILE), vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
        assert!(restore(&ws, &mut RunOptions::default()).is_err());
        assert!(save(&ws, &request("Replacement")).is_err());
        assert_eq!(std::fs::metadata(ws.root.join(FILE)).unwrap().len(), MAX_BYTES + 1);
        std::fs::remove_file(ws.root.join(FILE)).unwrap();
        std::fs::create_dir(ws.root.join(FILE)).unwrap();
        assert!(restore(&ws, &mut RunOptions::default()).is_err());
        assert!(save(&ws, &request("Replacement")).is_err());
        assert!(ws.root.join(FILE).is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_request_link_is_not_treated_as_an_absent_request() {
        let (_dir, ws) = project();
        std::fs::create_dir_all(ws.inbox_dir()).unwrap();
        let path = ws.root.join(FILE);
        std::os::unix::fs::symlink("missing-request.json", &path).unwrap();
        assert!(restore(&ws, &mut RunOptions::default()).is_err());
        assert!(save(&ws, &request("Replacement")).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_link(&path).unwrap(), PathBuf::from("missing-request.json"));
    }
}
