//! Notes the person adds while the builder works, handed over at the builder's next step instead
//! of after its whole turn. The run writes each one to `inbox/notes/<id>.json`; a coding agent
//! that runs a command after every tool call (Claude Code's PostToolUse hook, running
//! `craft-anything-cli builder-notes <dir>`) claims what's there by renaming it to
//! `<id>.read.json` and gives the text to the model; the run sees the rename and shows the note as
//! read. The rename is the one moment a note changes hands, so "take back" works until then.
//! Notes nobody claimed still go in after the turn, as before. A note's file also keeps the
//! person's own words ([`Left`]), so a note still waiting when the app closes isn't lost: the
//! next run takes it as its own waiting note ([`take_left`]).
//! A local prompt claims a durable note as `<id>.prompt.json`. Before submission it becomes
//! `<id>.sending.json`, so a crash or failed receipt cannot replay a possibly accepted prompt.
//! Confirmed refusals return to the prepared state; hook receipts survive until acknowledged.

use craft_anything_evidence::{ErrorCode, ToolError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const NOTE_VERSION: u32 = 1;
const ACCEPTANCES: &str = "accepted";
const ACCEPTANCE_VERSION: u32 = 1;

fn check_version(file: &serde_json::Value) -> Result<(), craft_anything_evidence::ToolError> {
    match file.get("version") {
        None => Ok(()), // Earlier notes had no version or delivery metadata.
        Some(version) if version.as_u64() == Some(u64::from(NOTE_VERSION)) => Ok(()),
        _ => Err(craft_anything_evidence::ToolError::unsupported("The saved note has an unsupported format and is left unchanged.")),
    }
}

/// Where a project's notes wait for the builder.
pub fn notes_dir(inbox: &Path) -> PathBuf {
    inbox.join("notes")
}

fn pending(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn read(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.read.json"))
}

fn prompt(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.prompt.json"))
}

fn sending(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.sending.json"))
}

fn accepted(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.accepted.json"))
}

/// A note as the person sent it: what a later run sends if this one ends before handing it over.
/// `text` is without the Just-ask answers the hand-over text may add, so a run in the other mode
/// adds only the ones it may show.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Left {
    pub text: String,
    pub shown: String,
    #[serde(default)]
    pub pictures: Vec<PathBuf>,
    /// When the person added it, so a later run doesn't take it for a request made after a stop
    /// ([`craft_anything_engine::tools::deep::resume_for`]). An older version's note has none.
    #[serde(default)]
    pub added: Option<std::time::SystemTime>,
}

/// A saved waiting note already included in a following request. Both its id and its original
/// contents must match: a later note reusing an old id still belongs to the next run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Carried {
    pub id: u64,
    pub note: Left,
}

impl From<&super::Note> for Carried {
    fn from(note: &super::Note) -> Self {
        Self { id: note.id, note: Left { text: note.text.clone(), shown: note.shown.clone(), pictures: note.pictures.clone(), added: Some(note.added) } }
    }
}

impl Carried {
    /// A real older payload has no time to compare with its restored runtime request.
    /// This does not invent an undated identity for a missing slot or a newly added note.
    pub(super) fn undated_matches(&self, restored: &Carried) -> bool {
        self.note.added.is_none()
            && self.id == restored.id
            && self.note.text == restored.note.text
            && self.note.shown == restored.note.shown
            && self.note.pictures == restored.note.pictures
    }

    /// Older records did not save a request time; restoring one gives its runtime note a
    /// time without changing the identity of the original serialized request.
    pub(super) fn matches_note(&self, note: &super::Note) -> bool {
        self.id == note.id
            && self.note.text == note.text
            && self.note.shown == note.shown
            && self.note.pictures == note.pictures
            && self.note.added.is_none_or(|added| added == note.added)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptanceReceipt {
    version: u32,
    identity: String,
}

fn acceptance_fingerprint(note: &Carried) -> Result<String, ToolError> {
    let value = serde_json::to_value(note).map_err(|error| ToolError::internal(error.to_string()))?;
    Ok(craft_anything_evidence::sha256_hex(craft_anything_evidence::canonical_json(&value).as_bytes()))
}

fn regular_note_directory(path: &Path) -> Result<bool, ToolError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(ToolError::invalid(format!("The note receipt folder is not a regular directory: {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ToolError::io(path.display(), error)),
    }
}

fn regular_note_file(path: &Path) -> Result<bool, ToolError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(ToolError::invalid(format!("The note receipt is not a regular file: {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ToolError::io(path.display(), error)),
    }
}

/// Lifecycle reservations exclude copy/delete but allow two workers. This stable sibling
/// lock serializes note ownership transitions without disappearing when old notes are cleared.
fn with_submission_lock<T>(dir: &Path, action: impl FnOnce() -> Result<T, ToolError>) -> Result<T, ToolError> {
    let parent = dir.parent().ok_or_else(|| ToolError::invalid("The waiting notes have no parent folder."))?;
    std::fs::create_dir_all(parent).map_err(|error| ToolError::io(parent.display(), error))?;
    regular_note_directory(parent)?;
    let path = dir.with_extension("submission.lock");
    let file = craft_anything_platform::fs::open_lock_file(&path, true)?;
    let since = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if since.elapsed() < Duration::from_secs(2) => std::thread::sleep(Duration::from_millis(5)),
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(ToolError::new(ErrorCode::TimedOut, "Another worker is updating this project's note submission.")
                    .with_remediation("Keep the request and retry after that submission finishes."));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(ToolError::io(path.display(), error)),
        }
    }
    action()
}

fn acceptance_path(dir: &Path, note: &Carried) -> Result<PathBuf, ToolError> {
    Ok(dir.join(ACCEPTANCES).join(format!("{}.json", acceptance_fingerprint(note)?)))
}

fn has_receipt(dir: &Path, note: &Carried) -> Result<bool, ToolError> {
    if !regular_note_directory(dir)? || !regular_note_directory(&dir.join(ACCEPTANCES))? {
        return Ok(false);
    }
    let path = acceptance_path(dir, note)?;
    if !regular_note_file(&path)? {
        return Ok(false);
    }
    let bytes = craft_anything_platform::fs::read_file_capped(&path, 4096)?;
    if !regular_note_file(&path)? {
        return Err(ToolError::new(ErrorCode::FileChanged, "The note acceptance receipt changed while it was read."));
    }
    let receipt: AcceptanceReceipt = serde_json::from_slice(&bytes).map_err(|error| ToolError::invalid(error.to_string()))?;
    if receipt.version != ACCEPTANCE_VERSION {
        return Err(ToolError::unsupported("The note acceptance receipt has an unsupported format and is left unchanged."));
    }
    if receipt.identity != acceptance_fingerprint(note)? {
        return Err(ToolError::invalid("The note acceptance receipt names a different saved identity."));
    }
    Ok(true)
}

/// Earlier versions could leave this full-payload acceptance marker after cleanup failed.
/// Preserve that evidence too; malformed or linked records cannot mean "never accepted".
fn legacy_acceptance(dir: &Path, id: u64) -> Result<Option<Carried>, ToolError> {
    recorded_identity(dir, &accepted(dir, id), id, true)
}

fn recorded_identity(dir: &Path, path: &Path, id: u64, require_left: bool) -> Result<Option<Carried>, ToolError> {
    if !regular_note_directory(dir)? {
        return Ok(None);
    }
    if !regular_note_file(path)? {
        return Ok(None);
    }
    let bytes = read_note_payload(path)?;
    if !regular_note_file(path)? {
        return Err(ToolError::new(ErrorCode::FileChanged, "The note delivery receipt changed while it was read."));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| ToolError::invalid(error.to_string()))?;
    check_version(&value)?;
    if value.get("id").and_then(serde_json::Value::as_u64) != Some(id) {
        return Err(ToolError::invalid("The note delivery receipt names a different note."));
    }
    let left = value.get("left").cloned().unwrap_or(serde_json::Value::Null);
    if left.is_null() && !require_left {
        return Ok(None);
    }
    let note = serde_json::from_value(left).map_err(|error| ToolError::invalid(format!("The note delivery receipt cannot identify its request: {error}")))?;
    Ok(Some(Carried { id, note }))
}

// Waiting notes have no public text-size limit and save_note can repeat their text. Read
// the payloads that API accepts with the platform's regular-file and fallible-allocation
// checks; the small, fixed-format acceptance receipts stay capped.
fn read_note_payload(path: &Path) -> Result<Vec<u8>, ToolError> {
    craft_anything_platform::fs::read_file_capped(path, u64::MAX)
}

fn note_identity(note: &super::Note, origin: Option<&Carried>) -> Result<Carried, ToolError> {
    if origin.is_some_and(|original| !original.matches_note(note)) {
        return Err(ToolError::invalid("The waiting note names a different saved identity."));
    }
    Ok(Carried::from(note))
}

/// A numeric filename is only a slot. A different process can reuse it after the earlier
/// payload was accepted, so check every record before replacing or retiring any of them.
fn check_slot_owner(dir: &Path, identity: &Carried, original: Option<&Carried>) -> Result<(), ToolError> {
    for path in [pending(dir, identity.id), prompt(dir, identity.id), read(dir, identity.id), sending(dir, identity.id)] {
        if let Some(saved) = recorded_identity(dir, &path, identity.id, true)?
            && saved != *identity
            && original != Some(&saved)
        {
            return Err(ToolError::new(ErrorCode::FileChanged, "Another note owns this saved note slot; its records were left unchanged.")
                .with_remediation("Keep this window open and reconcile the other window's waiting notes before retrying."));
        }
    }
    Ok(())
}

fn was_accepted(dir: &Path, note: &Carried) -> Result<bool, ToolError> {
    let receipt = has_receipt(dir, note)?;
    let legacy = legacy_acceptance(dir, note.id)?;
    Ok(receipt || legacy.as_ref() == Some(note))
}

fn record_acceptance(dir: &Path, note: &Carried) -> Result<(), ToolError> {
    if has_receipt(dir, note)? {
        return Ok(());
    }
    let directory = dir.join(ACCEPTANCES);
    match std::fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(ToolError::io(directory.display(), error)),
    }
    regular_note_directory(&directory)?;
    let receipt = AcceptanceReceipt { version: ACCEPTANCE_VERSION, identity: acceptance_fingerprint(note)? };
    let bytes = serde_json::to_vec(&receipt).map_err(|error| ToolError::internal(error.to_string()))?;
    craft_anything_engine::project::write_atomic(&acceptance_path(dir, note)?, &bytes)
}

fn retire_acceptance(dir: &Path, note: &Carried) -> Result<(), ToolError> {
    if has_receipt(dir, note)? {
        let path = acceptance_path(dir, note)?;
        std::fs::remove_file(&path).map_err(|error| ToolError::io(path.display(), error))?;
    }
    if legacy_acceptance(dir, note.id)?.as_ref() == Some(note) {
        let path = accepted(dir, note.id);
        std::fs::remove_file(&path).map_err(|error| ToolError::io(path.display(), error))?;
    }
    Ok(())
}

fn accepted_carried() -> ToolError {
    ToolError::new(
        ErrorCode::FileChanged,
        "A note included in this request was already accepted by the builder. The request has been kept without sending it again.",
    )
    .with_remediation("Read the builder's conversation and keep any new instructions before retrying.")
}

/// Leave a note for the builder's next step: `text` is what the agent's hook hands over.
pub fn hand_over(dir: &Path, id: u64, text: &str, left: Option<&Left>) -> Result<(), craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || save_note(&pending(dir, id), id, text, left, &[], false, None))
}

fn save_note(
    path: &Path,
    id: u64,
    text: &str,
    left: Option<&Left>,
    questions: &[craft_anything_engine::questions::AskedQuestion],
    delivered: bool,
    returned: Option<&Carried>,
) -> Result<(), craft_anything_evidence::ToolError> {
    let dir = path.parent().ok_or_else(|| craft_anything_evidence::ToolError::invalid("The waiting note has no folder."))?;
    std::fs::create_dir_all(dir).map_err(|e| craft_anything_evidence::ToolError::io(dir.display(), e))?;
    let bytes =
        serde_json::to_vec(&serde_json::json!({"version": NOTE_VERSION, "id": id, "text": text, "left": left, "questions": questions, "delivered": delivered, "returned": returned}))
            .map_err(|e| craft_anything_evidence::ToolError::internal(e.to_string()))?;
    craft_anything_engine::project::write_atomic(path, &bytes)
}

pub(super) fn hand_over_note(dir: &Path, note: &super::Note, text: &str, delivered: bool) -> Result<(), craft_anything_evidence::ToolError> {
    hand_over_note_with_origin(dir, note, text, delivered, None)
}

pub(super) fn hand_over_note_with_origin(dir: &Path, note: &super::Note, text: &str, delivered: bool, origin: Option<&Carried>) -> Result<(), ToolError> {
    with_submission_lock(dir, || {
        let identity = note_identity(note, origin)?;
        check_slot_owner(dir, &identity, origin)?;
        if was_accepted(dir, &identity)? || origin.map(|original| was_accepted(dir, original)).transpose()?.unwrap_or(false) {
            return Err(accepted_carried());
        }
        if regular_note_file(&read(dir, note.id))? || regular_note_file(&sending(dir, note.id))? {
            return Err(ToolError::new(ErrorCode::FileChanged, "This note has already been claimed and cannot be staged as a waiting note."));
        }
        // Ordinary recovery retains its original serialized identity across another exit
        // or hook claim. Keeping that identity does not authorize a confirmed return.
        let left = origin.map(|original| &original.note).unwrap_or(&identity.note);
        save_note(&pending(dir, note.id), note.id, text, Some(left), &note.questions, delivered, None)?;
        retire_prepared(dir, note.id)
    })
}

pub(super) struct Waiting {
    pub id: u64,
    pub note: Left,
    pub delivered: bool,
    pub returned: Option<Carried>,
}

/// The notes an earlier run left waiting (the app closed before the builder took them, #1620),
/// oldest first. A file without the person's words (from before they were kept) can't be sent
/// safely and is left out, as is one that isn't a note; read notes were handed over already. A
/// folder or file that can't be read is an error, not "no notes".
fn waiting(dir: &Path, carried: &[Carried]) -> std::io::Result<Vec<Waiting>> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(".prompt.json").or_else(|| name.strip_suffix(".json")))
            .and_then(|n| n.parse::<u64>().ok())
        {
            files.push((id, entry.path()));
        }
    }
    files.sort_unstable();
    // A restart may see the atomic restaging write before its older prepared name was
    // removed. Both names are the same request; the ordinary pending record comes first.
    files.dedup_by_key(|(id, _)| *id);
    let mut notes = Vec::new();
    for (id, path) in files {
        let bytes = std::fs::read(path)?;
        let Ok(file) = serde_json::from_slice::<serde_json::Value>(&bytes) else { continue };
        check_version(&file).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.message))?;
        if let Some(note) = file.get("left").and_then(|left| serde_json::from_value::<Left>(left.clone()).ok())
            && !note.text.trim().is_empty()
            && !carried.iter().any(|c| c.id == id && c.note == note)
        {
            let returned: Option<Carried> = serde_json::from_value(file.get("returned").cloned().unwrap_or(serde_json::Value::Null))
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            if let Some(origin) = &returned {
                let mut restored = note.clone();
                restored.added = origin.note.added;
                if origin.id != id || origin.note != restored || (origin.note.added.is_some() && origin.note.added != note.added) {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "The returned note names a different saved identity."));
                }
            }
            notes.push(Waiting { id, note, delivered: file.get("delivered").and_then(serde_json::Value::as_bool).unwrap_or(false), returned });
        }
    }
    Ok(notes)
}

fn left(dir: &Path, carried: &[Carried]) -> std::io::Result<Vec<Left>> {
    waiting(dir, carried).map(|notes| notes.into_iter().map(|note| note.note).collect())
}

pub(super) fn displayed(dir: &Path) -> Result<Vec<Carried>, craft_anything_evidence::ToolError> {
    waiting(dir, &[])
        .map(|notes| notes.into_iter().filter(|note| note.delivered).map(|note| Carried { id: note.id, note: note.note }).collect())
        .map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))
}

/// Keep the hook's original receipts through startup, including its exact attached answers.
/// A receipt is bookkeeping work, never a request to send to the builder again.
pub(super) fn pending_acknowledgements(dir: &Path) -> Result<Vec<super::Note>, craft_anything_evidence::ToolError> {
    let entries = match std::fs::read_dir(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))?,
    };
    let mut notes = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".read.json")).and_then(|id| id.parse::<u64>().ok()) else { continue };
        let bytes = std::fs::read(entry.path()).map_err(|error| craft_anything_evidence::ToolError::io(entry.path().display(), error))?;
        let file: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| craft_anything_evidence::ToolError::invalid(error.to_string()))?;
        check_version(&file)?;
        let Some(left) = file.get("left").filter(|left| !left.is_null()) else { continue };
        let left: Left = serde_json::from_value(left.clone()).map_err(|error| craft_anything_evidence::ToolError::invalid(error.to_string()))?;
        let questions = file.get("questions").cloned().unwrap_or_else(|| serde_json::json!([]));
        let questions = serde_json::from_value(questions).map_err(|error| craft_anything_evidence::ToolError::invalid(error.to_string()))?;
        notes.push(super::Note {
            id,
            text: left.text,
            shown: left.shown,
            pictures: left.pictures,
            questions,
            added: left.added.unwrap_or(std::time::UNIX_EPOCH),
        });
    }
    notes.sort_by_key(|note| note.id);
    Ok(notes)
}

/// An interrupted local submission needs reconciliation: neither acceptance nor refusal is
/// known. Leave every record in place and tell the caller before clearing any waiting notes.
pub(super) fn check_handoffs(dir: &Path) -> Result<(), craft_anything_evidence::ToolError> {
    let entries = match std::fs::read_dir(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result.map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))?,
    };
    for entry in entries {
        let entry = entry.map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))?;
        if entry.file_name().to_str().is_some_and(|name| name.ends_with(".sending.json")) {
            return Err(craft_anything_evidence::ToolError::new(
                craft_anything_evidence::ErrorCode::FileChanged,
                "A previous note submission may already have reached the builder. Its saved request has been kept without sending it again.",
            )
            .with_remediation("Check the builder's conversation before retrying or removing the saved note submission."));
        }
    }
    Ok(())
}

pub(super) fn recover(dir: &Path, carried: &[Carried]) -> Result<(Vec<Waiting>, Vec<super::Note>), craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || recover_locked(dir, carried))
}

fn recover_locked(dir: &Path, carried: &[Carried]) -> Result<(Vec<Waiting>, Vec<super::Note>), ToolError> {
    check_handoffs(dir)?;
    let mut read = pending_acknowledgements(dir)?;
    let mut notes = waiting(dir, &[]).map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))?;
    // A confirmed lost/empty turn writes this explicit return before retiring acceptance.
    // Its durable payload authorizes recovery even if that cleanup was interrupted.
    for note in notes.iter().filter(|note| note.returned.is_some()) {
        retire_acceptance(dir, &Carried { id: note.id, note: note.note.clone() })?;
        if let Some(origin) = &note.returned {
            retire_acceptance(dir, origin)?;
        }
    }
    // A return may have published its prepared record just before interruption prevented
    // retiring the old hook receipt. It supersedes that receipt even when a new request
    // already carries the returned note.
    for note in notes.iter().filter(|note| note.returned.is_some()) {
        let runtime_match = read.iter().any(|ack| ack.id == note.id && Carried::from(ack).note == note.note);
        let original_match = if !runtime_match && read.iter().any(|ack| ack.id == note.id) {
            recorded_identity(dir, &self::read(dir, note.id), note.id, false)?.as_ref() == note.returned.as_ref()
        } else {
            false
        };
        if runtime_match || original_match {
            retire_read(dir, note.id)?;
            read.retain(|ack| ack.id != note.id);
        }
    }
    for carried in carried {
        if was_accepted(dir, carried)? {
            return Err(accepted_carried());
        }
        let saved = notes.iter().find(|note| note.id == carried.id);
        let legacy = saved.map(|note| Carried { id: note.id, note: note.note.clone() }).filter(|note| note.undated_matches(carried));
        if legacy.as_ref().map(|original| was_accepted(dir, original)).transpose()?.unwrap_or(false) {
            return Err(accepted_carried());
        }
        if saved.is_some_and(|note| note.note != carried.note && note.returned.as_ref() != Some(carried) && legacy.is_none()) {
            return Err(craft_anything_evidence::ToolError::new(
                craft_anything_evidence::ErrorCode::FileChanged,
                "A carried note's saved identity changed before this run could start.",
            )
            .with_remediation("Keep both requests and check the waiting notes before continuing."));
        }
        if read.iter().any(|note| note.id == carried.id) || !take_for_prompt_locked(dir, carried.id)? {
            return Err(craft_anything_evidence::ToolError::new(
                craft_anything_evidence::ErrorCode::FileChanged,
                "A note included in this request was already read by the builder. The request has been kept without sending it again.",
            )
            .with_remediation("Read the builder's conversation and keep any new instructions before retrying."));
        }
        // Its text is already in the successor's initial prompt and display decision, but
        // the adapter has not accepted that prompt. Keep it as acceptance work until then.
        if let Some(note) = notes.iter_mut().find(|note| note.id == carried.id) {
            note.delivered = true;
        } else {
            // A retained run may have kept this note only in memory after a failed save.
            // Restage that payload too before the successor can start its worker.
            notes.push(Waiting { id: carried.id, note: carried.note.clone(), delivered: true, returned: None });
        }
    }
    // The next run restages each waiting note under its original id before starting its
    // worker. Keep the old payload until that write succeeds, including a failed startup.
    Ok((notes, read))
}

fn retire_prepared(dir: &Path, id: u64) -> Result<(), craft_anything_evidence::ToolError> {
    match std::fs::remove_file(prompt(dir, id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
    }
}

fn clear_unclaimed(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name == ACCEPTANCES || name.ends_with(".read.json") || name.ends_with(".sending.json") || name.ends_with(".accepted.json"))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Start a run's notes: an empty folder, and the notes an earlier run left waiting. `wanted`
/// may be false only when the caller already owns every note; a following message should use
/// [`take_uncarried`] to identify the ones it carries. Ids restart with the process, so the old
/// files can't stay. When they can't be read, the folder is moved aside, not deleted.
pub fn take_left(dir: &Path, wanted: bool) -> Vec<Left> {
    take_left_with(dir, wanted, &[])
}

/// Recover waiting notes except those whose exact saved identity the new message carries.
pub fn take_uncarried(dir: &Path, carried: &[Carried]) -> Vec<Left> {
    take_left_with(dir, true, carried)
}

fn take_left_with(dir: &Path, wanted: bool, carried: &[Carried]) -> Vec<Left> {
    with_submission_lock(dir, || Ok(take_left_locked(dir, wanted, carried))).unwrap_or_else(|error| {
        log::warn!("{}", error.for_people());
        Vec::new()
    })
}

fn take_left_locked(dir: &Path, wanted: bool, carried: &[Carried]) -> Vec<Left> {
    if let Err(error) = check_handoffs(dir) {
        log::warn!("{}", error.for_people());
        return Vec::new();
    }
    match left(dir, carried) {
        Ok(notes) => {
            clear_unclaimed(dir);
            if wanted { notes } else { Vec::new() }
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            log::warn!("The notes waiting in {} use an unsupported format and are left unchanged: {error}", dir.display());
            Vec::new()
        }
        Err(e) => {
            // Moving acceptance evidence out of the active folder would let a stale queued
            // request mistake its accepted note for a memory-only handoff.
            let has_receipts = std::fs::symlink_metadata(dir.join(ACCEPTANCES)).is_ok()
                || std::fs::read_dir(dir).map_or(true, |entries| {
                    entries.into_iter().any(|entry| entry.map_or(true, |entry| entry.file_name().to_str().is_some_and(|name| name.ends_with(".accepted.json"))))
                });
            if has_receipts {
                log::warn!("Couldn't read the notes waiting in {} ({e}); their delivery evidence is left in place.", dir.display());
                return Vec::new();
            }
            let aside = dir
                .with_file_name(format!("notes-unread-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()));
            match std::fs::rename(dir, &aside) {
                Ok(()) => log::warn!("Couldn't read the notes waiting in {} ({e}); they're kept in {}", dir.display(), aside.display()),
                Err(moved) => log::warn!("Couldn't read the notes waiting in {} ({e}), or move them aside ({moved})", dir.display()),
            }
            Vec::new()
        }
    }
}

/// Take a note back before the builder read it: true when it was still waiting.
pub fn take_back(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || take_back_locked(dir, id))
}

/// A retained window knows the complete note identity. A missing payload is memory-only
/// only when neither its hook marker nor its lasting acceptance receipt says it was read.
pub(super) fn take_back_note(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<bool, ToolError> {
    with_submission_lock(dir, || {
        let identity = Carried::from(note);
        if let Some(origin) = origin
            && !origin.matches_note(note)
        {
            return Err(ToolError::invalid("The note withdrawal names a different saved identity."));
        }
        check_slot_owner(dir, &identity, origin)?;
        if was_accepted(dir, &identity)? || origin.map(|identity| was_accepted(dir, identity)).transpose()?.unwrap_or(false) {
            return Ok(false);
        }
        Ok(take_back_locked(dir, note.id)? || !was_read_checked(dir, note.id)?)
    })
}

fn take_back_locked(dir: &Path, id: u64) -> Result<bool, ToolError> {
    if sending(dir, id).try_exists().map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))? {
        return Err(craft_anything_evidence::ToolError::new(
            craft_anything_evidence::ErrorCode::FileChanged,
            "This note may already have reached the builder and cannot be taken back until its submission is checked.",
        ));
    }
    let mut removed = false;
    for path in [pending(dir, id), prompt(dir, id)] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(craft_anything_evidence::ToolError::io(path.display(), error)),
        }
    }
    Ok(removed)
}

/// Claim a waiting note for the next prompt against the hook's atomic rename, retaining its
/// durable contents until acceptance. A note without any file is memory-only (its hand-over
/// write failed); a read marker belongs to the hook.
/// An I/O error must not be mistaken for ownership while a pending file can still be claimed.
#[cfg(test)]
pub(super) fn take_for_prompt(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || take_for_prompt_locked(dir, id))
}

pub(super) fn take_note_for_prompt(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<bool, ToolError> {
    with_submission_lock(dir, || take_note_for_prompt_locked(dir, note, origin))
}

fn take_note_for_prompt_locked(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<bool, ToolError> {
    let identity = note_identity(note, origin)?;
    check_slot_owner(dir, &identity, origin)?;
    if was_accepted(dir, &identity)? || origin.map(|original| was_accepted(dir, original)).transpose()?.unwrap_or(false) {
        return Err(accepted_carried());
    }
    if regular_note_file(&sending(dir, note.id))? {
        return Err(ToolError::new(ErrorCode::FileChanged, "The note already has an unfinished submission."));
    }
    take_for_prompt_locked(dir, note.id)
}

fn take_for_prompt_locked(dir: &Path, id: u64) -> Result<bool, ToolError> {
    match std::fs::symlink_metadata(pending(dir, id)) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(craft_anything_evidence::ToolError::invalid("The waiting note isn't a regular file.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
    }
    match std::fs::rename(pending(dir, id), prompt(dir, id)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match std::fs::symlink_metadata(prompt(dir, id)) {
            Ok(metadata) if metadata.is_file() => Ok(true),
            Ok(_) => Err(craft_anything_evidence::ToolError::invalid("The prepared note isn't a regular file.")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => was_read_checked(dir, id).map(|claimed| !claimed),
            Err(error) => Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
        },
        Err(error) => Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
    }
}

/// Publish uncertainty before invoking the adapter. Memory-only notes need a record too:
/// the adapter may accept them just before the process or filesystem fails.
pub(super) fn begin_prompt(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<(), craft_anything_evidence::ToolError> {
    begin_prompt_with(dir, note, origin, || {})
}

fn begin_prompt_with(dir: &Path, note: &super::Note, origin: Option<&Carried>, checked: impl FnOnce()) -> Result<(), ToolError> {
    with_submission_lock(dir, || {
        // Preparation and submission are separate calls. Reclaim a matching pending copy
        // and recheck its owner here, before the adapter can accept the in-memory text.
        if !take_note_for_prompt_locked(dir, note, origin)? {
            return Err(ToolError::new(ErrorCode::FileChanged, "The note was already read by the builder and cannot be submitted again."));
        }
        checked();
        if !regular_note_file(&prompt(dir, note.id))? {
            save_note(&prompt(dir, note.id), note.id, &note.text, Some(&Carried::from(note).note), &note.questions, false, None)?;
        }
        std::fs::rename(prompt(dir, note.id), sending(dir, note.id)).map_err(|error| ToolError::io(dir.display(), error))
    })
}

pub(super) fn refuse_prompt(dir: &Path, id: u64) -> Result<(), craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || std::fs::rename(sending(dir, id), prompt(dir, id)).map_err(|error| ToolError::io(dir.display(), error)))
}

/// Record local acceptance while the same project reservation still covers the send. A
/// failed rename leaves the pre-submission uncertainty record, never a recoverable prompt.
pub(super) fn accept_prompt(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<(), craft_anything_evidence::ToolError> {
    with_submission_lock(dir, || accept_prompt_locked(dir, note, origin))
}

fn accept_prompt_locked(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<(), ToolError> {
    let id = note.id;
    if !regular_note_file(&sending(dir, id))? {
        return Err(ToolError::invalid("The note has no pre-submission record to acknowledge."));
    }
    // Retain any earlier incarnation of this numeric id before replacing its legacy marker.
    if let Some(previous) = legacy_acceptance(dir, id)? {
        record_acceptance(dir, &previous)?;
    }
    record_acceptance(dir, &Carried::from(note))?;
    if let Some(origin) = origin {
        record_acceptance(dir, origin)?;
    }
    match std::fs::rename(sending(dir, id), accepted(dir, id)) {
        Ok(()) => {
            let _ = std::fs::remove_file(accepted(dir, id));
            Ok(())
        }
        Err(error) => Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
    }
}

/// Keep a failed confirmed return's publication boundary in the retained run. A published
/// payload may already have been consumed by another worker before cleanup can be retried.
#[derive(Default)]
pub(super) struct ReturnProgress {
    published: bool,
}

/// Publish a confirmed return before retiring its old marker. Once published, only finish
/// the matching prepared record; never recreate a return another worker already consumed.
pub(super) fn return_note(dir: &Path, note: &super::Note, origin: Option<&Carried>, progress: &mut ReturnProgress) -> Result<(), ToolError> {
    return_note_with(dir, note, origin, progress, || {}, || {})
}

pub(super) fn return_note_with(
    dir: &Path,
    note: &super::Note,
    origin: Option<&Carried>,
    progress: &mut ReturnProgress,
    checked: impl FnOnce(),
    published: impl FnOnce(),
) -> Result<(), ToolError> {
    with_submission_lock(dir, || return_note_locked(dir, note, origin, progress, checked, published))
}

fn return_note_locked(
    dir: &Path,
    note: &super::Note,
    origin: Option<&Carried>,
    progress: &mut ReturnProgress,
    checked: impl FnOnce(),
    published: impl FnOnce(),
) -> Result<(), ToolError> {
    let identity = Carried::from(note);
    let original = origin.unwrap_or(&identity);
    if !original.matches_note(note) {
        return Err(ToolError::invalid("The returned note names a different saved identity."));
    }
    if progress.published {
        // Another worker can recover and consume a published return even when this caller's
        // cleanup failed. Its stale in-memory authority must never recreate that payload or
        // retire the newer acceptance. Only finish the matching prepared return still on disk.
        let changed = || {
            ToolError::new(ErrorCode::FileChanged, "The previously returned note is no longer waiting under its original saved identity.")
                .with_remediation("Keep this window open and check the other builder's conversation before sending these instructions again.")
        };
        let bytes = read_note_payload(&prompt(dir, note.id)).map_err(|error| if error.code == ErrorCode::NotFound { changed() } else { error })?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| changed())?;
        check_version(&value)?;
        let saved: Option<Left> = serde_json::from_value(value.get("left").cloned().unwrap_or_default()).map_err(|_| changed())?;
        let returned: Option<Carried> = serde_json::from_value(value.get("returned").cloned().unwrap_or_default()).map_err(|_| changed())?;
        if value.get("id").and_then(serde_json::Value::as_u64) != Some(note.id)
            || value.get("text").and_then(serde_json::Value::as_str) != Some(note.text.as_str())
            || value.get("delivered").and_then(serde_json::Value::as_bool) != Some(true)
            || saved.as_ref() != Some(&identity.note)
            || returned.as_ref() != Some(original)
        {
            return Err(changed());
        }
    }
    check_slot_owner(dir, &identity, Some(original))?;
    checked();
    if !progress.published {
        save_note(&prompt(dir, note.id), note.id, &note.text, Some(&identity.note), &note.questions, true, Some(original))?;
        progress.published = true;
    }
    published();
    retire_acceptance(dir, &identity)?;
    retire_acceptance(dir, original)?;
    for path in [read(dir, note.id), pending(dir, note.id), sending(dir, note.id)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(craft_anything_evidence::ToolError::io(path.display(), error)),
        }
    }
    Ok(())
}

/// Restoring already displayed instructions is not proof of a lost turn. In particular it
/// cannot retire an acceptance recorded by another queued request in the meantime.
pub(super) fn restage_note(dir: &Path, note: &super::Note, origin: Option<&Carried>) -> Result<(), ToolError> {
    with_submission_lock(dir, || {
        if !take_note_for_prompt_locked(dir, note, origin)? {
            return Err(ToolError::new(ErrorCode::FileChanged, "The displayed note was already read by the builder and cannot be restaged."));
        }
        // A display marker or an original identity is not a confirmed return. Preserve
        // return authority only when this matching prepared payload already records it.
        let path = prompt(dir, note.id);
        let returned: Option<Carried> = if regular_note_file(&path)? {
            let value: serde_json::Value = serde_json::from_slice(&read_note_payload(&path)?).map_err(|error| ToolError::invalid(error.to_string()))?;
            serde_json::from_value(value.get("returned").cloned().unwrap_or(serde_json::Value::Null)).map_err(|error| ToolError::invalid(error.to_string()))?
        } else {
            None
        };
        if returned.as_ref().is_some_and(|original| !original.matches_note(note)) {
            return Err(ToolError::invalid("The returned note names a different saved identity."));
        }
        let identity = Carried::from(note);
        let left = if returned.is_some() { &identity.note } else { origin.map(|original| &original.note).unwrap_or(&identity.note) };
        save_note(&path, note.id, &note.text, Some(left), &note.questions, true, returned.as_ref())
    })
}

/// The builder has read the note (it was claimed).
pub fn was_read(dir: &Path, id: u64) -> bool {
    read(dir, id).is_file()
}

pub(super) fn was_read_checked(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {
    let path = read(dir, id);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(craft_anything_evidence::ToolError::invalid(format!("The note read marker isn't a regular file: {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(craft_anything_evidence::ToolError::io(path.display(), error)),
    }
}

/// Done with a note: its files go.
pub fn forget(dir: &Path, id: u64) {
    let _ = with_submission_lock(dir, || {
        let _ = std::fs::remove_file(pending(dir, id));
        let _ = std::fs::remove_file(read(dir, id));
        let _ = std::fs::remove_file(prompt(dir, id));
        Ok(())
    });
}

pub(super) fn finish_acknowledgement(dir: &Path, id: u64) -> Result<(), craft_anything_evidence::ToolError> {
    finish_acknowledgement_with(dir, id, || {})
}

fn finish_acknowledgement_with(dir: &Path, id: u64, recorded: impl FnOnce()) -> Result<(), ToolError> {
    with_submission_lock(dir, || {
        // Read and retire this exact hook receipt under the same lock as a confirmed return.
        // Otherwise an acknowledgement paused after reading could re-accept a returned note.
        // A marker without Left cannot produce proof and remains as the older receipt.
        let Some(identity) = recorded_identity(dir, &read(dir, id), id, false)? else { return Ok(()) };
        recorded();
        record_acceptance(dir, &identity)?;
        retire_read(dir, id)
    })
}

fn retire_read(dir: &Path, id: u64) -> Result<(), ToolError> {
    match std::fs::remove_file(read(dir, id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(craft_anything_evidence::ToolError::io(dir.display(), error)),
    }
}

/// Start a run with no notes left over from an earlier one (ids restart with the process).
pub fn clear(dir: &Path) {
    let _ = with_submission_lock(dir, || {
        clear_unclaimed(dir);
        Ok(())
    });
}

/// For the agent's hook: claim every waiting note, oldest first, and return their texts. A note
/// another claimer (or "take back") got first is skipped.
pub fn claim(dir: &Path) -> Vec<String> {
    try_claim(dir).unwrap_or_else(|error| {
        log::warn!("{}", error.for_people());
        Vec::new()
    })
}

/// The hook must distinguish a busy submission from a turn with no waiting instructions.
pub fn try_claim(dir: &Path) -> Result<Vec<String>, ToolError> {
    with_submission_lock(dir, || Ok(claim_locked(dir)))
}

fn claim_locked(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut ids: Vec<u64> =
        entries.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).and_then(|n| n.parse::<u64>().ok())).collect();
    ids.sort_unstable();
    ids.into_iter()
        .filter_map(|id| {
            let text = std::fs::read(pending(dir, id)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())?;
            check_version(&text).ok()?;
            std::fs::rename(pending(dir, id), read(dir, id)).ok()?;
            text.get("text").and_then(serde_json::Value::as_str).map(String::from)
        })
        .collect()
}

/// The notes as context for the builder's next step, or nothing: what a coding agent's hook
/// prints, and what the API-backend loop adds after a step's tool results.
pub fn context(texts: &[String]) -> Option<String> {
    if texts.is_empty() {
        return None;
    }
    let list = texts.iter().map(|t| format!("- {t}")).collect::<Vec<_>>().join("\n");
    // Stated as facts: the agent reads it as context, not as an order from the tool.
    Some(format!(
        "The person added this while you were working:\n{list}\nIt applies to the work from here on, and your reply can say how you took it into account."
    ))
}

/// What the hook prints for the agent: the notes as context for its next step, or nothing.
pub fn hook_output(texts: &[String]) -> Option<String> {
    let context = context(texts)?;
    Some(serde_json::json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": context}}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn future_note_formats_stay_untouched_by_recovery_and_hooks() {
        for name in ["7.json", "7.prompt.json", "7.read.json"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            let future = br#"{"version":2,"id":7,"text":"Keep the future request","left":{"text":"Keep the future request","shown":"Future"}}"#;
            std::fs::write(&path, future).unwrap();
            assert!(recover(&dir, &[]).is_err());
            assert!(claim(&dir).is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), future);
        }
    }

    #[test]
    fn a_returned_note_supersedes_its_old_hook_receipt_even_when_carried() {
        for carried in [false, true] {
            for missing_time in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let dir = notes_dir(temp.path());
                let note = super::super::Note {
                    id: 7,
                    text: "Return the lost instructions".into(),
                    shown: "The original request".into(),
                    pictures: Vec::new(),
                    questions: Vec::new(),
                    added: std::time::UNIX_EPOCH + std::time::Duration::from_secs(7),
                };
                let identity = Carried::from(&note);
                let mut original = identity.clone();
                if missing_time {
                    original.note.added = None;
                }
                hand_over(&dir, note.id, &note.text, Some(&original.note)).unwrap();
                assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text));
                // Simulate interruption after return_note publishes the recoverable payload
                // but before it retires the original hook receipt, whose time may be unknown.
                save_note(&prompt(&dir, note.id), note.id, &note.text, Some(&identity.note), &[], true, Some(&original)).unwrap();
                let carried_notes = if carried { std::slice::from_ref(&original) } else { &[] };
                let (waiting, read) = recover(&dir, carried_notes).unwrap();
                assert!(read.is_empty(), "a lost conversation's old hook receipt is no longer an acknowledgement to resume");
                assert!(!was_read(&dir, note.id));
                assert_eq!(waiting.len(), 1, "carrying the note in a prompt does not prove the adapter accepted it");
                assert_eq!(waiting[0].note, identity.note);
                assert!(waiting[0].delivered, "the earlier feed row is already recorded in either recovery path");
                assert!(prompt(&dir, note.id).is_file(), "retain the payload until submission is accepted");
            }
        }
    }

    #[test]
    fn a_hook_claimed_carried_note_is_not_recreated_as_memory_only() {
        let temp = tempfile::tempdir().unwrap();
        let dir = notes_dir(temp.path());
        let note = Left { text: "Already delivered by the hook".into(), shown: "Keep this request".into(), pictures: Vec::new(), added: None };
        hand_over(&dir, 7, &note.text, Some(&note)).unwrap();
        assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text));
        let receipt = std::fs::read(read(&dir, 7)).unwrap();
        let error = recover(&dir, &[Carried { id: 7, note }]).err().expect("a stale carried snapshot cannot replay the hook's request");
        assert_eq!(error.code, craft_anything_evidence::ErrorCode::FileChanged);
        assert!(error.message.contains("already read"));
        assert_eq!(std::fs::read(read(&dir, 7)).unwrap(), receipt);
        assert!(!pending(&dir, 7).exists() && !prompt(&dir, 7).exists());
    }

    #[test]
    fn a_note_changes_hands_once_and_can_be_taken_back_until_then() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        assert!(claim(&dir).is_empty(), "no folder, nothing to claim");
        hand_over(&dir, 2, "make the header blue", None).unwrap();
        hand_over(&dir, 10, "add a contact form", None).unwrap();
        hand_over(&dir, 3, "never mind the footer", None).unwrap();
        assert!(take_back(&dir, 3).unwrap(), "still waiting: it can be taken back");
        assert_eq!(claim(&dir), ["make the header blue", "add a contact form"], "oldest first, by number");
        assert!(was_read(&dir, 2) && was_read(&dir, 10) && !was_read(&dir, 3));
        assert!(!take_back(&dir, 2).unwrap(), "read notes can't be taken back");
        assert!(claim(&dir).is_empty(), "each note is handed over once");
        forget(&dir, 2);
        assert!(!was_read(&dir, 2));
        clear(&dir);
        assert!(was_read(&dir, 10), "clearing waiting notes retains unfinished acknowledgement evidence");
        forget(&dir, 10);
        clear(&dir);
        assert!(!dir.exists());
    }

    #[test]
    fn notes_nobody_took_are_left_for_the_next_run() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        assert!(left(&dir, &[]).unwrap().is_empty(), "no folder, nothing left");
        let note = |text: &str| Left { text: text.into(), shown: format!("{text} (shown)"), pictures: vec![PathBuf::from("pictures/a.png")], added: None };
        hand_over(&dir, 10, "add a form, with what was asked in Just ask", Some(&note("add a form"))).unwrap();
        hand_over(&dir, 2, "make it blue", Some(&note("make it blue"))).unwrap();
        hand_over(&dir, 3, "taken by the hook", Some(&note("taken by the hook"))).unwrap();
        hand_over(&dir, 4, "from an older version", None).unwrap();
        hand_over(&dir, 5, " ", Some(&note(" "))).unwrap();
        std::fs::write(dir.join("6.json"), b"{not json").unwrap();
        std::fs::rename(dir.join("3.json"), dir.join("3.read.json")).unwrap();
        assert_eq!(left(&dir, &[]).unwrap(), [note("make it blue"), note("add a form")], "oldest first, the person's words without the answers");
        assert_eq!(claim(&dir)[0], "make it blue", "the hook still reads the hand-over text");
    }

    #[test]
    fn a_run_takes_the_left_notes_and_starts_with_an_empty_folder() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        // When it was added goes with it, so a run after a restart doesn't take it for a request
        // made after a stop of Ghidra (#1903 review).
        let added = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(1_794_000_000_123_456_789);
        let note = Left { text: "make it blue".into(), shown: "make it blue".into(), pictures: Vec::new(), added: Some(added) };
        assert!(take_left(&dir, true).is_empty(), "no folder, nothing left");
        hand_over(&dir, 1, "make it blue", Some(&note)).unwrap();
        assert!(take_left(&dir, false).is_empty() && !dir.exists(), "a run with its own message clears them");
        hand_over(&dir, 1, "make it blue", Some(&note)).unwrap();
        assert_eq!(take_left(&dir, true), std::slice::from_ref(&note));
        assert!(!dir.exists(), "their old ids can't clash with this run's");

        // One that can't be read: nothing is deleted, the folder is kept aside.
        hand_over(&dir, 1, "make it blue", Some(&note)).unwrap();
        std::fs::create_dir_all(dir.join("2.json")).unwrap();
        assert!(left(&dir, &[]).is_err());
        assert!(take_left(&dir, true).is_empty() && !dir.exists());
        let lock = dir.with_extension("submission.lock");
        assert!(lock.is_file(), "moving unread notes keeps the permanent coordination file in place");
        let aside: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.path()).filter(|path| path != &lock).collect();
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert!(aside[0].file_name().unwrap().to_string_lossy().starts_with("notes-unread-") && aside[0].join("1.json").is_file());
    }

    #[test]
    fn only_the_exact_waiting_note_carried_by_a_request_is_omitted() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        let added = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let note = Left { text: "make it blue".into(), shown: "Blue".into(), pictures: vec![PathBuf::from("blue.png")], added: Some(added) };
        let carried = Carried::from(&super::super::Note {
            id: 7,
            text: note.text.clone(),
            shown: note.shown.clone(),
            pictures: note.pictures.clone(),
            questions: Vec::new(),
            added,
        });
        hand_over(&dir, 7, &note.text, Some(&note)).unwrap();
        hand_over(&dir, 8, &note.text, Some(&note)).unwrap();
        assert_eq!(take_uncarried(&dir, std::slice::from_ref(&carried)), std::slice::from_ref(&note), "another note with the same words is still waiting");
        let changed = Left { pictures: vec![PathBuf::from("another-blue.png")], ..note };
        hand_over(&dir, 7, &changed.text, Some(&changed)).unwrap();
        assert_eq!(take_uncarried(&dir, &[carried]), [changed], "reusing an id must not discard different content");
    }

    #[test]
    fn a_prepared_prompt_is_recoverable_until_accepted_or_taken_back() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        let note = Left {
            text: "make it blue".into(),
            shown: "Blue".into(),
            pictures: vec![PathBuf::from("pictures/blue.png")],
            added: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(7)),
        };
        for accepted in [false, true] {
            hand_over(&dir, 7, "make it blue, including its answers", Some(&note)).unwrap();
            assert!(take_for_prompt(&dir, 7).unwrap());
            assert!(!pending(&dir, 7).exists());
            assert!(prompt(&dir, 7).is_file());
            assert!(claim(&dir).is_empty(), "a prepared prompt cannot also be read by the hook");
            assert!(take_for_prompt(&dir, 7).unwrap(), "a refused prompt can be prepared again");
            if accepted {
                let runtime = super::super::Note {
                    id: 7,
                    text: note.text.clone(),
                    shown: note.shown.clone(),
                    pictures: note.pictures.clone(),
                    questions: Vec::new(),
                    added: note.added.unwrap(),
                };
                begin_prompt(&dir, &runtime, None).unwrap();
                accept_prompt(&dir, &runtime, None).unwrap();
                assert!(take_left(&dir, true).is_empty(), "accepted prompts never replay after a restart");
            } else {
                assert_eq!(take_left(&dir, true), std::slice::from_ref(&note), "a restart retains the exact unaccepted request");
            }
        }
        hand_over(&dir, 7, &note.text, Some(&note)).unwrap();
        assert!(take_for_prompt(&dir, 7).unwrap());
        assert!(take_back(&dir, 7).unwrap());
        assert!(take_left(&dir, true).is_empty(), "taking back a refused prompt removes its durable copy too");
        hand_over(&dir, 7, &note.text, Some(&note)).unwrap();
        assert!(take_for_prompt(&dir, 7).unwrap());
        forget(&dir, 7);
        assert!(take_left(&dir, true).is_empty());
        assert!(take_for_prompt(&dir, 8).unwrap(), "an initially memory-only note remains usable");
        let memory =
            super::super::Note { id: 8, text: note.text, shown: note.shown, pictures: note.pictures, questions: Vec::new(), added: note.added.unwrap() };
        assert!(accept_prompt(&dir, &memory, None).is_err(), "a missing pre-submission record cannot prove that the acceptance receipt was saved");
        begin_prompt(&dir, &memory, None).unwrap();
        assert!(sending(&dir, 8).is_file(), "memory-only notes also have an uncertainty record before submission");
        accept_prompt(&dir, &memory, None).unwrap();
        assert!(take_left(&dir, true).is_empty(), "the accepted memory-only note does not become a recovered request");
        assert!(was_accepted(&dir, &Carried::from(&memory)).unwrap(), "clearing waiting records retains the durable acceptance evidence");
    }

    #[test]
    fn an_obstructed_acceptance_keeps_uncertainty_until_a_confirmed_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = notes_dir(temp.path());
        let note = super::super::Note {
            id: 7,
            text: "Keep the complete request".into(),
            shown: "Complete request".into(),
            pictures: vec![PathBuf::from("pictures/request.png")],
            questions: Vec::new(),
            added: std::time::SystemTime::now(),
        };
        hand_over_note(&dir, &note, &note.text, false).unwrap();
        assert!(take_for_prompt(&dir, note.id).unwrap());
        begin_prompt(&dir, &note, None).unwrap();
        let submitted = std::fs::read(sending(&dir, note.id)).unwrap();
        let stored = temp.path().join("blocked-notes");
        std::fs::rename(&dir, &stored).unwrap();
        std::fs::write(&dir, b"temporarily obstructed folder").unwrap();
        assert!(accept_prompt(&dir, &note, None).is_err());
        assert!(std::fs::remove_file(sending(&dir, note.id)).is_err(), "both receipt rename and fallback removal are unavailable");
        assert!(recover(&dir, &[]).is_err());
        std::fs::remove_file(&dir).unwrap();
        std::fs::rename(&stored, &dir).unwrap();
        assert!(recover(&dir, &[]).is_err(), "restoring storage cannot turn an uncertain acceptance into a new request");
        assert_eq!(std::fs::read(sending(&dir, note.id)).unwrap(), submitted, "reconciliation retains the original payload");
        assert!(take_back(&dir, note.id).is_err(), "an uncertain send cannot be reported as withdrawn");
        refuse_prompt(&dir, note.id).unwrap();
        let (waiting, read) = recover(&dir, &[]).unwrap();
        assert!(read.is_empty());
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].note, Carried::from(&note).note, "a confirmed refusal still recovers automatically");
    }

    fn accepted_note_fixture() -> super::super::Note {
        super::super::Note {
            id: 7,
            text: "Keep the original instructions".into(),
            shown: "Original request".into(),
            pictures: vec![PathBuf::from("pictures/original.png")],
            questions: Vec::new(),
            added: std::time::UNIX_EPOCH + std::time::Duration::from_secs(7),
        }
    }

    #[test]
    fn text_only_hook_records_do_not_authorize_prompt_ownership() {
        for left in ["null", "missing", "malformed"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            hand_over(&dir, note.id, &note.text, None).unwrap();
            let path = pending(&dir, note.id);
            let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            match left {
                "missing" => {
                    assert!(value.as_object_mut().unwrap().remove("left").is_some());
                }
                "malformed" => value["left"] = serde_json::json!("not a saved request identity"),
                _ => assert_eq!(left, "null"),
            }
            let bytes = serde_json::to_vec(&value).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let error = take_note_for_prompt(&dir, &note, None).expect_err("matching text and a numeric id do not establish complete prompt ownership");
            assert_eq!(error.code, ErrorCode::BadInput);
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "an unidentified hook record stays intact");
            assert!(!prompt(&dir, note.id).exists() && !sending(&dir, note.id).exists() && !read(&dir, note.id).exists());
            assert!(!accepted(&dir, note.id).exists() && !dir.join(ACCEPTANCES).exists(), "a rejected claim cannot create acceptance evidence");
            if left != "malformed" {
                assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text), "the public hook still consumes its top-level text");
                assert_eq!(std::fs::read(read(&dir, note.id)).unwrap(), bytes);
                assert!(claim(&dir).is_empty(), "the legacy hook payload is delivered only once");
            }
        }
    }

    #[test]
    fn restaging_a_displayed_note_preserves_the_current_slot_owner() {
        for suffix in ["json", "prompt.json", "read.json", "sending.json"] {
            for field in ["text", "shown", "pictures", "added"] {
                let temp = tempfile::tempdir().unwrap();
                let dir = notes_dir(temp.path());
                let note = accepted_note_fixture();
                let mut other = note.clone();
                match field {
                    "text" => other.text.push_str(" from another window"),
                    "shown" => other.shown.push_str(" from another window"),
                    "pictures" => other.pictures.push(PathBuf::from("another-window.png")),
                    _ => other.added += Duration::from_secs(1),
                }
                hand_over_note(&dir, &other, &other.text, false).unwrap();
                match suffix {
                    "prompt.json" => assert!(take_for_prompt(&dir, other.id).unwrap()),
                    "read.json" => assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&other.text)),
                    "sending.json" => begin_prompt(&dir, &other, None).unwrap(),
                    _ => assert_eq!(suffix, "json"),
                }
                let paths = [pending(&dir, note.id), prompt(&dir, note.id), read(&dir, note.id), sending(&dir, note.id)];
                let before: Vec<_> = paths.iter().map(std::fs::read).map(Result::ok).collect();
                let error = restage_note(&dir, &note, Some(&Carried::from(&note))).expect_err("restaging must reject a different saved slot owner");
                assert_eq!(error.code, ErrorCode::FileChanged);
                assert_eq!(
                    paths.iter().map(std::fs::read).map(Result::ok).collect::<Vec<_>>(),
                    before,
                    "restaging cannot replace a different {field} in {suffix}"
                );
            }
        }
    }

    #[test]
    fn a_matching_note_or_an_empty_slot_can_still_be_prepared() {
        for saved in [false, true] {
            for missing_time in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let dir = notes_dir(temp.path());
                let note = accepted_note_fixture();
                let mut origin = Carried::from(&note);
                if missing_time {
                    origin.note.added = None;
                }
                if saved {
                    hand_over(&dir, note.id, &note.text, Some(&origin.note)).unwrap();
                }
                assert!(take_note_for_prompt(&dir, &note, Some(&origin)).unwrap());
                restage_note(&dir, &note, Some(&origin)).unwrap();
                begin_prompt(&dir, &note, Some(&origin)).unwrap();
                assert!(claim(&dir).is_empty(), "a local submission is not also available to the hook");
                accept_prompt(&dir, &note, Some(&origin)).unwrap();
                assert!(was_accepted(&dir, &origin).unwrap());
            }
        }
    }

    #[test]
    fn starting_a_prepared_note_claims_its_matching_pending_copy() {
        let temp = tempfile::tempdir().unwrap();
        let dir = notes_dir(temp.path());
        let note = accepted_note_fixture();
        hand_over_note(&dir, &note, &note.text, false).unwrap();
        assert!(take_note_for_prompt(&dir, &note, None).unwrap());
        // A second reader restages the same request between local preparation and send.
        hand_over_note(&dir, &note, &note.text, false).unwrap();
        assert!(pending(&dir, note.id).is_file());
        assert!(!prompt(&dir, note.id).exists());
        begin_prompt(&dir, &note, None).unwrap();
        assert!(!pending(&dir, note.id).exists(), "submission must claim a matching pending copy before the hook can deliver it too");
        assert!(sending(&dir, note.id).is_file());
        assert!(claim(&dir).is_empty());
        accept_prompt(&dir, &note, None).unwrap();
        assert!(was_accepted(&dir, &Carried::from(&note)).unwrap());
    }

    #[test]
    fn a_displayed_legacy_origin_does_not_authorize_a_confirmed_return() {
        let temp = tempfile::tempdir().unwrap();
        let dir = notes_dir(temp.path());
        let note = accepted_note_fixture();
        let mut origin = Carried::from(&note);
        origin.note.added = None;
        save_note(&prompt(&dir, note.id), note.id, &note.text, Some(&origin.note), &[], true, None).unwrap();
        restage_note(&dir, &note, Some(&origin)).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(prompt(&dir, note.id)).unwrap()).unwrap();
        assert!(value["returned"].is_null(), "a displayed-only record cannot acquire confirmed-return authority");
        assert!(value["left"]["added"].is_null());
        record_acceptance(&dir, &origin).unwrap();
        let path = acceptance_path(&dir, &origin).unwrap();
        let receipt = std::fs::read(&path).unwrap();
        assert!(recover(&dir, std::slice::from_ref(&origin)).is_err());
        assert_eq!(std::fs::read(path).unwrap(), receipt, "recovery cannot retire acceptance using a display marker");
    }

    #[test]
    fn a_confirmed_return_preserves_another_notes_reused_slot() {
        for suffix in ["json", "prompt.json", "read.json", "sending.json"] {
            for changed_text in [false, true] {
                for missing_time in [false, true] {
                    let temp = tempfile::tempdir().unwrap();
                    let dir = notes_dir(temp.path());
                    let note = accepted_note_fixture();
                    let mut origin = Carried::from(&note);
                    if missing_time {
                        origin.note.added = None;
                    }
                    begin_prompt(&dir, &note, Some(&origin)).unwrap();
                    accept_prompt(&dir, &note, Some(&origin)).unwrap();
                    assert!(recover(&dir, &[]).unwrap().0.is_empty(), "acceptance receipts do not reserve a numeric id for a new process");

                    let mut newer = note.clone();
                    if changed_text {
                        newer.text = "The other process's different request".into();
                    } else {
                        newer.added += Duration::from_secs(1);
                    }
                    hand_over_note(&dir, &newer, &newer.text, false).unwrap();
                    match suffix {
                        "prompt.json" => assert!(take_for_prompt(&dir, note.id).unwrap()),
                        "read.json" => assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&newer.text)),
                        "sending.json" => {
                            assert!(take_for_prompt(&dir, note.id).unwrap());
                            begin_prompt(&dir, &newer, None).unwrap();
                        }
                        _ => assert_eq!(suffix, "json"),
                    }
                    let paths = [
                        pending(&dir, note.id),
                        prompt(&dir, note.id),
                        read(&dir, note.id),
                        sending(&dir, note.id),
                        acceptance_path(&dir, &Carried::from(&note)).unwrap(),
                        acceptance_path(&dir, &origin).unwrap(),
                    ];
                    let before: Vec<_> = paths.iter().map(std::fs::read).map(Result::ok).collect();
                    let mut progress = ReturnProgress::default();
                    let error = return_note(&dir, &note, Some(&origin), &mut progress).unwrap_err();
                    assert_eq!(error.code, ErrorCode::FileChanged);
                    assert!(!progress.published, "a conflicting slot must be refused before any return is published");
                    let after: Vec<_> = paths.iter().map(std::fs::read).map(Result::ok).collect();
                    assert_eq!(after, before, "a return must preserve every other request record and both old acceptance receipts ({suffix})");
                    assert!(was_accepted(&dir, &origin).unwrap(), "the failed return still retains its acceptance evidence");
                }
            }
        }
    }

    #[test]
    fn withdrawal_cannot_succeed_during_another_workers_prompt_claim() {
        use craft_anything_engine::workspace::{TargetRef, Workspace};
        use std::sync::mpsc;

        let temp = tempfile::tempdir().unwrap();
        let ws = Workspace::create(temp.path(), "Claim against withdrawal", "Build it", TargetRef::None).unwrap();
        let dir = notes_dir(&ws.inbox_dir());
        let note = accepted_note_fixture();
        hand_over_note(&dir, &note, &note.text, false).unwrap();
        assert!(take_for_prompt(&dir, note.id).unwrap());
        let owner = ws.identity().unwrap().clone();
        let (checked, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (withdrawn, claimed) = std::thread::scope(|scope| {
            let first_owner = owner.clone();
            let (first_dir, first_note) = (&dir, &note);
            let first = scope.spawn(move || {
                let _project = first_owner.reserve().unwrap();
                begin_prompt_with(first_dir, first_note, None, || {
                    checked.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                })
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            let second = scope.spawn(|| {
                let _project = owner.reserve().unwrap();
                take_back_note(&dir, &note, None)
            });
            let withdrawn = second.join().unwrap();
            release.send(()).unwrap();
            (withdrawn, first.join().unwrap())
        });
        assert!(matches!(withdrawn, Err(error) if error.code == ErrorCode::TimedOut), "a competing claim cannot be reported as a successful withdrawal");
        claimed.unwrap();
        assert!(sending(&dir, note.id).is_file(), "the winning worker retains its pre-submission record");
        assert!(take_back_note(&dir, &note, None).is_err(), "the completed claim is still not withdrawable");
        accept_prompt(&dir, &note, None).unwrap();
        assert!(!take_back_note(&dir, &note, None).unwrap(), "cleaned-up acceptance cannot become a memory-only withdrawal");
    }

    #[test]
    fn a_hook_receipt_still_prevents_withdrawal_after_its_read_marker_is_retired() {
        for missing_time in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            let mut origin = Carried::from(&note);
            if missing_time {
                origin.note.added = None;
            }
            hand_over(&dir, note.id, &note.text, Some(&origin.note)).unwrap();
            assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text));
            finish_acknowledgement(&dir, note.id).unwrap();
            assert!(!was_read_checked(&dir, note.id).unwrap());
            assert!(!pending(&dir, note.id).exists() && !prompt(&dir, note.id).exists());
            let receipt = acceptance_path(&dir, &origin).unwrap();
            let before = std::fs::read(&receipt).unwrap();
            assert!(!take_back_note(&dir, &note, Some(&origin)).unwrap(), "a lasting full-identity receipt is still a delivered note");
            assert_eq!(std::fs::read(&receipt).unwrap(), before);

            let mut memory_only = note.clone();
            memory_only.text = "A different unsaved note under the same numeric id".into();
            assert!(take_back_note(&dir, &memory_only, None).unwrap(), "an unrelated receipt does not prevent withdrawing a genuine memory-only note");
            assert_eq!(std::fs::read(&receipt).unwrap(), before);
        }
    }

    #[test]
    fn a_note_writer_cannot_enter_a_checked_return_slot() {
        use craft_anything_engine::workspace::{TargetRef, Workspace};
        use std::sync::mpsc;

        for legacy_writer in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let ws = Workspace::create(temp.path(), "Write against return", "Build it", TargetRef::None).unwrap();
            let dir = notes_dir(&ws.inbox_dir());
            let note = accepted_note_fixture();
            begin_prompt(&dir, &note, None).unwrap();
            accept_prompt(&dir, &note, None).unwrap();
            let mut newer = note.clone();
            newer.text = "Keep the other window's request".into();
            let owner = ws.identity().unwrap().clone();
            let (checked, ready) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let (written, returned) = std::thread::scope(|scope| {
                let first_owner = owner.clone();
                let (first_dir, first_note) = (&dir, &note);
                let first = scope.spawn(move || {
                    let _project = first_owner.reserve().unwrap();
                    return_note_with(
                        first_dir,
                        first_note,
                        None,
                        &mut ReturnProgress::default(),
                        || {
                            checked.send(()).unwrap();
                            resume.recv_timeout(Duration::from_secs(10)).unwrap();
                        },
                        || {},
                    )
                });
                ready.recv_timeout(Duration::from_secs(5)).unwrap();
                let second = scope.spawn(|| {
                    let _project = owner.reserve().unwrap();
                    if legacy_writer {
                        hand_over(&dir, newer.id, &newer.text, Some(&Carried::from(&newer).note))
                    } else {
                        hand_over_note(&dir, &newer, &newer.text, false)
                    }
                });
                let written = second.join().unwrap();
                release.send(()).unwrap();
                (written, first.join().unwrap())
            });
            assert!(
                matches!(written, Err(error) if error.code == ErrorCode::TimedOut),
                "a writer cannot publish between a return's ownership check and cleanup"
            );
            returned.unwrap();
            let returned = std::fs::read(prompt(&dir, note.id)).unwrap();
            assert_eq!(hand_over_note(&dir, &newer, &newer.text, false).unwrap_err().code, ErrorCode::FileChanged);
            assert_eq!(std::fs::read(prompt(&dir, note.id)).unwrap(), returned, "a later ordinary write cannot clear the other owner's prepared return");
            assert!(!pending(&dir, note.id).exists());
        }
    }

    #[test]
    fn overlapping_shared_reservations_cannot_claim_one_carried_note_twice() {
        use craft_anything_engine::workspace::{TargetRef, Workspace};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, mpsc};

        let temp = tempfile::tempdir().unwrap();
        let ws = Workspace::create(temp.path(), "Concurrent carried note", "Build it", TargetRef::None).unwrap();
        let dir = notes_dir(&ws.inbox_dir());
        let note = accepted_note_fixture();
        let mut origin = Carried::from(&note);
        origin.note.added = None;
        hand_over(&dir, note.id, &origin.note.text, Some(&origin.note)).unwrap();
        let (waiting, _) = recover(&dir, std::slice::from_ref(&origin)).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(recover(&dir, std::slice::from_ref(&origin)).unwrap().0.len(), 1);
        // Both readers recovered the same payload. Each worker below holds a shared project
        // reservation. Pause the first after its receipt check, before its durable claim.
        let (checked, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let accepted = Arc::new(AtomicUsize::new(0));
        let owner = ws.identity().unwrap().clone();
        std::thread::scope(|scope| {
            let first_owner = owner.clone();
            let (first_dir, first_note, first_origin, first_accepted) = (&dir, &note, &origin, &accepted);
            let first = scope.spawn(move || {
                let _project = first_owner.reserve().unwrap();
                begin_prompt_with(first_dir, first_note, Some(first_origin), || {
                    checked.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                })?;
                first_accepted.fetch_add(1, Ordering::SeqCst);
                accept_prompt(first_dir, first_note, Some(first_origin))
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            let second = scope.spawn(|| {
                let _project = owner.reserve().unwrap();
                begin_prompt(&dir, &note, Some(&origin))?;
                accepted.fetch_add(1, Ordering::SeqCst);
                accept_prompt(&dir, &note, Some(&origin))
            });
            let second_result = second.join().unwrap();
            release.send(()).unwrap();
            first.join().unwrap().unwrap();
            assert!(second_result.is_err(), "a concurrent reader cannot pass the first worker's receipt check and claim");
        });
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "only the owner of the durable claim may submit this identity");
        assert!(was_accepted(&dir, &origin).unwrap());
        assert!(was_accepted(&dir, &Carried::from(&note)).unwrap());
        assert!(!sending(&dir, note.id).exists());
        assert!(begin_prompt(&dir, &note, Some(&origin)).is_err(), "a later reader is rejected by the lasting receipt as well");
    }

    #[test]
    fn a_delayed_hook_acknowledgement_cannot_accept_a_confirmed_return_again() {
        use craft_anything_engine::workspace::{TargetRef, Workspace};
        use std::sync::mpsc;

        let temp = tempfile::tempdir().unwrap();
        let ws = Workspace::create(temp.path(), "Concurrent hook acknowledgement", "Build it", TargetRef::None).unwrap();
        let dir = notes_dir(&ws.inbox_dir());
        let note = accepted_note_fixture();
        let mut origin = Carried::from(&note);
        origin.note.added = None;
        hand_over(&dir, note.id, &note.text, Some(&origin.note)).unwrap();
        assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text));
        let owner = ws.identity().unwrap().clone();
        let (recorded, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        std::thread::scope(|scope| {
            let first_owner = owner.clone();
            let (first_dir, id) = (&dir, note.id);
            let acknowledgement = scope.spawn(move || {
                let _project = first_owner.reserve().unwrap();
                finish_acknowledgement_with(first_dir, id, || {
                    recorded.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                })
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            let returned = scope.spawn(|| {
                let _project = owner.reserve().unwrap();
                let mut progress = ReturnProgress::default();
                let result = return_note(&dir, &note, Some(&origin), &mut progress);
                (result, progress)
            });
            let (result, mut progress) = returned.join().unwrap();
            release.send(()).unwrap();
            acknowledgement.join().unwrap().unwrap();
            if let Err(error) = result {
                assert_eq!(error.code, ErrorCode::TimedOut, "only the acknowledgement's short lock should delay the return");
                let _project = owner.reserve().unwrap();
                return_note(&dir, &note, Some(&origin), &mut progress).unwrap();
            }
        });
        assert!(prompt(&dir, note.id).is_file());
        assert!(!was_read(&dir, note.id));
        assert!(!was_accepted(&dir, &origin).unwrap(), "an older hook acknowledgement cannot recreate acceptance after the confirmed return");
        assert!(!was_accepted(&dir, &Carried::from(&note)).unwrap());
        restage_note(&dir, &note, Some(&origin)).unwrap();
        let (waiting, read) = recover(&dir, &[]).unwrap();
        assert!(read.is_empty());
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].returned.as_ref(), Some(&origin));
    }

    #[test]
    fn acceptance_keeps_the_exact_identity_after_cleanup_and_id_reuse() {
        for missing_time in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            let mut origin = Carried::from(&note);
            if missing_time {
                origin.note.added = None;
            }
            hand_over(&dir, note.id, &note.text, Some(&origin.note)).unwrap();
            take_for_prompt(&dir, note.id).unwrap();
            begin_prompt(&dir, &note, Some(&origin)).unwrap();
            accept_prompt(&dir, &note, Some(&origin)).unwrap();
            assert!(!sending(&dir, note.id).exists() && !accepted(&dir, note.id).exists());
            let receipt = acceptance_path(&dir, &origin).unwrap();
            let bytes = std::fs::read(&receipt).unwrap();
            assert!(take_uncarried(&dir, std::slice::from_ref(&origin)).is_empty());
            clear(&dir);
            assert_eq!(std::fs::read(&receipt).unwrap(), bytes, "routine cleanup cannot erase acceptance evidence");
            let error = recover(&dir, std::slice::from_ref(&origin)).err().expect("a saved copy is not a new memory-only note");
            assert_eq!(error.code, ErrorCode::FileChanged);
            assert!(error.message.contains("already accepted"));
            assert!(begin_prompt(&dir, &note, Some(&origin)).is_err(), "a second reader that already restored the old snapshot is rejected too");
            assert!(!prompt(&dir, note.id).exists());

            for changed_text in [false, true] {
                let mut newer = note.clone();
                if changed_text {
                    newer.text = "Different instructions under a reused id".into();
                } else {
                    newer.added += std::time::Duration::from_secs(1);
                }
                let identity = Carried::from(&newer);
                let (waiting, read) = recover(&dir, std::slice::from_ref(&identity)).unwrap();
                assert!(read.is_empty());
                assert_eq!(waiting.len(), 1);
                assert_eq!(waiting[0].note, identity.note, "id reuse compares the payload and original time");
                begin_prompt(&dir, &newer, None).unwrap();
                accept_prompt(&dir, &newer, None).unwrap();
                assert!(recover(&dir, std::slice::from_ref(&identity)).is_err());
                assert!(recover(&dir, std::slice::from_ref(&origin)).is_err(), "a later acceptance cannot erase the earlier identity");
            }
            // An unreadable unrelated waiting entry must not move the receipt directory aside.
            std::fs::create_dir(dir.join("8.json")).unwrap();
            assert!(take_left(&dir, true).is_empty());
            assert_eq!(std::fs::read(&receipt).unwrap(), bytes);
        }
    }

    #[test]
    fn confirmed_return_is_durable_before_its_acceptance_is_retired() {
        for interrupted in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            let mut origin = Carried::from(&note);
            origin.note.added = None; // The queued request predates saved note times.
            begin_prompt(&dir, &note, Some(&origin)).unwrap();
            accept_prompt(&dir, &note, Some(&origin)).unwrap();
            assert!(restage_note(&dir, &note, None).is_err(), "a display marker is not a confirmed return");
            if interrupted {
                save_note(&prompt(&dir, note.id), note.id, &note.text, Some(&Carried::from(&note).note), &[], true, Some(&origin)).unwrap();
                assert!(was_accepted(&dir, &origin).unwrap(), "the simulated interruption precedes proof retirement");
            } else {
                return_note(&dir, &note, Some(&origin), &mut ReturnProgress::default()).unwrap();
            }
            let (waiting, read) = recover(&dir, &[]).unwrap();
            assert!(read.is_empty());
            assert_eq!(waiting.len(), 1);
            assert_eq!(waiting[0].note, Carried::from(&note).note);
            assert!(waiting[0].delivered);
            assert!(!was_accepted(&dir, &origin).unwrap());
            assert!(!was_accepted(&dir, &Carried::from(&note)).unwrap());
            assert_eq!(recover(&dir, std::slice::from_ref(&origin)).unwrap().0.len(), 1, "a confirmed return retains the legacy carried identity too");
            assert!(claim(&dir).is_empty(), "the prepared return cannot be claimed by the old hook");
            begin_prompt(&dir, &note, Some(&origin)).unwrap();
            accept_prompt(&dir, &note, Some(&origin)).unwrap();
            assert!(recover(&dir, &[origin]).is_err(), "the legitimate resend installs its acceptance again");
        }
    }

    #[test]
    fn legacy_acceptance_and_invalid_receipts_are_never_memory_only() {
        for versioned in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            let identity = Carried::from(&note);
            save_note(&accepted(&dir, note.id), note.id, &note.text, Some(&identity.note), &[], false, None).unwrap();
            if !versioned {
                let path = accepted(&dir, note.id);
                let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                value.as_object_mut().unwrap().remove("version");
                std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            let original = std::fs::read(accepted(&dir, note.id)).unwrap();
            assert!(recover(&dir, std::slice::from_ref(&identity)).is_err());
            clear(&dir);
            assert_eq!(std::fs::read(accepted(&dir, note.id)).unwrap(), original);
            let mut reused = note.clone();
            reused.text = "A different request".into();
            begin_prompt(&dir, &reused, None).unwrap();
            accept_prompt(&dir, &reused, None).unwrap();
            assert!(was_accepted(&dir, &identity).unwrap(), "replacing a legacy marker first preserves its old identity");
        }
        for state in ["corrupt", "future", "mismatch", "directory", "parent_file"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let identity = Carried::from(&accepted_note_fixture());
            std::fs::create_dir_all(&dir).unwrap();
            record_acceptance(&dir, &identity).unwrap();
            let path = acceptance_path(&dir, &identity).unwrap();
            match state {
                "corrupt" => std::fs::write(&path, b"{broken").unwrap(),
                "future" => std::fs::write(
                    &path,
                    serde_json::to_vec(&serde_json::json!({"version": 2, "identity": acceptance_fingerprint(&identity).unwrap()})).unwrap(),
                )
                .unwrap(),
                "mismatch" => std::fs::write(&path, br#"{"version":1,"identity":"different"}"#).unwrap(),
                "directory" => {
                    std::fs::remove_file(&path).unwrap();
                    std::fs::create_dir(&path).unwrap();
                }
                _ => {
                    std::fs::remove_file(&path).unwrap();
                    std::fs::remove_dir(dir.join(ACCEPTANCES)).unwrap();
                    std::fs::write(dir.join(ACCEPTANCES), b"obstructed receipt folder").unwrap();
                }
            }
            let before = std::fs::read(&path).ok();
            assert!(recover(&dir, std::slice::from_ref(&identity)).is_err(), "{state}");
            assert!(begin_prompt(&dir, &accepted_note_fixture(), None).is_err(), "{state}");
            assert!(!pending(&dir, identity.id).exists() && !prompt(&dir, identity.id).exists(), "{state}");
            assert_eq!(std::fs::read(&path).ok(), before, "{state}: invalid evidence remains unchanged");
        }
    }

    #[test]
    fn finished_hook_acknowledgements_retain_the_original_identity() {
        for missing_time in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = notes_dir(temp.path());
            let note = accepted_note_fixture();
            let mut identity = Carried::from(&note);
            if missing_time {
                identity.note.added = None;
            }
            hand_over(&dir, note.id, &note.text, Some(&identity.note)).unwrap();
            assert_eq!(claim(&dir).as_slice(), std::slice::from_ref(&note.text));
            finish_acknowledgement(&dir, note.id).unwrap();
            assert!(!was_read(&dir, note.id));
            assert!(was_accepted(&dir, &identity).unwrap());
            let error = recover(&dir, std::slice::from_ref(&identity)).err().expect("a finished hook receipt cannot become a memory-only note");
            assert_eq!(error.code, ErrorCode::FileChanged);
            assert!(error.message.contains("already accepted"));
        }
        let temp = tempfile::tempdir().unwrap();
        let dir = notes_dir(temp.path());
        hand_over(&dir, 7, "Older note without its original words", None).unwrap();
        assert_eq!(claim(&dir).len(), 1);
        let receipt = std::fs::read(read(&dir, 7)).unwrap();
        finish_acknowledgement(&dir, 7).unwrap();
        assert_eq!(std::fs::read(read(&dir, 7)).unwrap(), receipt, "an unidentifiable old receipt is retained instead of inventing an identity");
        assert!(!dir.join(ACCEPTANCES).exists());
    }

    #[cfg(unix)]
    #[test]
    fn linked_acceptance_receipts_and_directories_fail_closed() {
        use std::os::unix::fs::symlink;
        for parent in [false, true] {
            for dangling in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let dir = notes_dir(temp.path());
                let note = accepted_note_fixture();
                let identity = Carried::from(&note);
                std::fs::create_dir_all(&dir).unwrap();
                record_acceptance(&dir, &identity).unwrap();
                let source = if parent { dir.join(ACCEPTANCES) } else { acceptance_path(&dir, &identity).unwrap() };
                let target = temp.path().join("receipt-target");
                std::fs::rename(&source, &target).unwrap();
                if dangling {
                    if parent {
                        std::fs::remove_dir_all(&target).unwrap();
                    } else {
                        std::fs::remove_file(&target).unwrap();
                    }
                }
                symlink(&target, &source).unwrap();
                assert!(recover(&dir, std::slice::from_ref(&identity)).is_err());
                assert!(begin_prompt(&dir, &note, None).is_err());
                assert_eq!(std::fs::read_link(&source).unwrap(), target);
                assert!(!prompt(&dir, note.id).exists());
            }
        }
    }

    #[test]
    fn the_hook_hands_the_notes_to_the_model_as_context() {
        assert!(hook_output(&[]).is_none(), "nothing printed when nothing waits");
        let out: serde_json::Value = serde_json::from_str(&hook_output(&["make it blue".into()]).unwrap()).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        let context = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(context.contains("- make it blue") && context.contains("applies to the work from here on"), "{context}");
    }
}
