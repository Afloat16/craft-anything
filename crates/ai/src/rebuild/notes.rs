//! Notes the person adds while the builder works, handed over at the builder's next step instead
//! of after its whole turn. The run writes each one to `inbox/notes/<id>.json`; a coding agent
//! that runs a command after every tool call (Claude Code's PostToolUse hook, running
//! `craft-anything-cli builder-notes <dir>`) claims what's there by renaming it to
//! `<id>.read.json` and gives the text to the model; the run sees the rename and shows the note as
//! read. The rename is the one moment a note changes hands, so "take back" works until then.
//! Notes nobody claimed still go in after the turn, as before. A note's file also keeps the
//! person's own words ([`Left`]), so a note still waiting when the app closes isn't lost: the
//! next run takes it as its own waiting note ([`take_left`]).
//! A local prompt claims a durable note as `<id>.prompt.json` until its adapter accepts it;
//! hooks cannot claim that name, while a later run can still recover an unaccepted prompt.

use craft_anything_engine::questions::AskedQuestion;
use craft_anything_evidence::ToolError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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

/// A durable delivery keeps the exact answers attached to the submitted words. The filename
/// distinguishes a waiting prompt from a send whose acceptance is not yet known.
#[derive(Serialize, Deserialize)]
struct SavedNote {
    #[serde(default)]
    version: u32,
    id: u64,
    text: String,
    left: Option<Left>,
    #[serde(default)]
    questions: Vec<AskedQuestion>,
    #[serde(default)]
    prompt: bool,
    #[serde(default)]
    returned: bool,
}

impl SavedNote {
    fn note(self) -> Option<super::Note> {
        let left = self.left?;
        Some(super::Note {
            id: self.id,
            text: left.text,
            shown: left.shown,
            pictures: left.pictures,
            questions: self.questions,
            added: left.added.unwrap_or(std::time::UNIX_EPOCH),
        })
    }
}

fn load_note(path: &Path) -> Result<SavedNote, ToolError> {
    let bytes = std::fs::read(path).map_err(|error| ToolError::io(path.display(), error))?;
    let saved: SavedNote = serde_json::from_slice(&bytes)
        .map_err(|error| ToolError::invalid(format!("Couldn't read the saved note in {}: {error}", path.display())))?;
    if saved.version > 1 {
        return Err(ToolError::invalid(format!("The saved note in {} needs a newer version of Craft Anything; it was left unchanged.", path.display())));
    }
    Ok(saved)
}

fn save_note(path: &Path, note: &SavedNote) -> Result<(), ToolError> {
    let bytes = serde_json::to_vec(note).map_err(|error| ToolError::internal(error.to_string()))?;
    craft_anything_engine::project::write_atomic(path, &bytes)
}

fn exists(path: &Path) -> Result<bool, ToolError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(ToolError::invalid(format!("The saved note isn't a regular file: {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ToolError::io(path.display(), error)),
    }
}

fn uncertain(path: &Path) -> ToolError {
    ToolError::invalid(format!("The builder may already have received the saved note in {}. It was not sent again.", path.display()))
        .with_remediation("Check the builder's conversation before retrying. Keep a copy of this note; restore it as a waiting .json note only if the builder did not receive it, or remove it after confirming delivery.")
}

/// Leave a note for the builder's next step: `text` is what the agent's hook hands over.
pub fn hand_over(dir: &Path, id: u64, text: &str, left: Option<&Left>) -> Result<(), ToolError> {
    hand_over_with_questions(dir, id, text, left, &[])
}

pub(super) fn hand_over_with_questions(
    dir: &Path,
    id: u64,
    text: &str,
    left: Option<&Left>,
    questions: &[AskedQuestion],
) -> Result<(), ToolError> {
    std::fs::create_dir_all(dir).map_err(|error| ToolError::io(dir.display(), error))?;
    save_note(&pending(dir, id), &SavedNote {
        version: 1,
        id,
        text: text.into(),
        left: left.cloned(),
        questions: questions.to_vec(),
        prompt: false,
        returned: false,
    })
}

/// State recovered under the original project's reservation, before another builder starts.
/// Delivered hook notes only resume acknowledgement; returned notes keep their delivery identity.
#[derive(Default)]
pub(super) struct Recovery {
    pub waiting: Vec<super::Note>,
    pub returned: HashSet<u64>,
    pub read: Vec<super::Note>,
    pub carried: Vec<super::Note>,
}

pub(super) fn recover(dir: &Path, carried: &[Carried]) -> Result<Recovery, ToolError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(ToolError::io(dir.display(), error)),
    };
    let mut ids = HashSet::new();
    if carried.iter().any(|note| !ids.insert(note.id)) {
        return Err(ToolError::invalid("The request contains the same carried note more than once."));
    }
    let mut files = Vec::new();
    for entry in entries.into_iter().flatten() {
        let entry = entry.map_err(|error| ToolError::io(dir.display(), error))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((id, state)) = [(".sending.json", 0), (".read.json", 1), (".prompt.json", 2), (".json", 3)]
            .into_iter()
            .find_map(|(suffix, state)| name.strip_suffix(suffix).and_then(|id| id.parse::<u64>().ok()).map(|id| (id, state)))
        else { continue };
        // Inspect uncertainty before carried-note filtering or any cleanup.
        if state == 0 {
            return Err(uncertain(&entry.path()));
        }
        if !exists(&entry.path())? {
            continue;
        }
        let saved = load_note(&entry.path())?;
        if saved.id != id || id == u64::MAX {
            return Err(ToolError::invalid(format!("The saved note has an invalid identity: {}", entry.path().display())));
        }
        if state == 1 && saved.prompt && !saved.returned {
            return Err(uncertain(&entry.path()));
        }
        if let Some(carried) = carried.iter().find(|carried| carried.id == id) {
            if saved.left.as_ref() != Some(&carried.note) {
                return Err(ToolError::invalid(format!("Waiting note {id} changed before this request started; both requests were left unchanged.")));
            }
            if state == 1 && !saved.returned {
                return Err(ToolError::invalid(format!("The hook already received note {id}; refresh the waiting notes before starting this request.")));
            }
        }
        files.push((id, state, entry.path(), saved));
    }
    files.sort_unstable_by_key(|(id, _, _, _)| *id);
    if let Some(pair) = files.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(ToolError::invalid(format!("More than one saved delivery owns note {}; the files were left unchanged.", pair[0].0)));
    }
    let mut recovered = Recovery::default();
    let recorded: HashSet<_> = files.iter().map(|(id, _, _, _)| *id).collect();
    for (id, state, _path, saved) in files {
        let returned = saved.returned;
        let Some(note) = saved.note().filter(|note| !note.text.trim().is_empty()) else { continue };
        if state == 1 && !returned {
            recovered.read.push(note);
        } else if carried.iter().any(|carried| *carried == Carried::from(&note)) {
            if !take_for_prompt(dir, id)? {
                return Err(ToolError::invalid(format!("The hook received note {id} while the request was being prepared; refresh its waiting notes.")));
            }
            recovered.carried.push(note);
        } else {
            if returned {
                recovered.returned.insert(id);
            }
            if take_for_prompt(dir, id)? {
                recovered.waiting.push(note);
            } else {
                recovered.read.push(note);
            }
        }
    }
    for carried in carried.iter().filter(|carried| !recorded.contains(&carried.id)) {
        if carried.id == u64::MAX {
            return Err(ToolError::invalid("The carried note has an invalid identity."));
        }
        recovered.carried.push(super::Note {
            id: carried.id,
            text: carried.note.text.clone(),
            shown: carried.note.shown.clone(),
            pictures: carried.note.pictures.clone(),
            questions: Vec::new(),
            added: carried.note.added.unwrap_or(std::time::UNIX_EPOCH),
        });
    }
    Ok(recovered)
}

/// Update recovered waiting words for this run's mode without making a prepared note hook-readable.
pub(super) fn refresh_waiting(dir: &Path, note: &super::Note, text: &str, returned: bool) -> Result<(), ToolError> {
    let path = if exists(&prompt(dir, note.id))? {
        prompt(dir, note.id)
    } else if exists(&pending(dir, note.id))? {
        pending(dir, note.id)
    } else {
        return Ok(()); // The carried request may have been memory-only from the start.
    };
    let left = Carried::from(note);
    save_note(&path, &SavedNote {
        version: 1,
        id: note.id,
        text: text.into(),
        left: Some(left.note),
        questions: note.questions.clone(),
        prompt: false,
        returned,
    })
}

/// A returned batch may already have been prepared and explicitly refused. Do not create
/// a second durable owner beside that replayable prompt while repairing its return record.
pub(super) fn prepare_returned(dir: &Path, note: &super::Note) -> Result<(), ToolError> {
    if exists(&sending(dir, note.id))? {
        return Err(uncertain(&sending(dir, note.id)));
    }
    if exists(&prompt(dir, note.id))? || exists(&pending(dir, note.id))? {
        return Ok(());
    }
    return_taken(dir, note)
}

/// Keep a request returned by an empty or lost turn, including the fact that its feed row
/// already belongs to this delivery. A read marker becomes waiting only after this write succeeds.
pub(super) fn return_taken(dir: &Path, note: &super::Note) -> Result<(), ToolError> {
    if exists(&sending(dir, note.id))? {
        return Err(uncertain(&sending(dir, note.id)));
    }
    std::fs::create_dir_all(dir).map_err(|error| ToolError::io(dir.display(), error))?;
    let left = Carried::from(note);
    save_note(&read(dir, note.id), &SavedNote {
        version: 1,
        id: note.id,
        text: note.text.clone(),
        left: Some(left.note),
        questions: note.questions.clone(),
        prompt: false,
        returned: true,
    })
}

/// The notes an earlier run left waiting (the app closed before the builder took them, #1620),
/// oldest first. A file without the person's words (from before they were kept) can't be sent
/// safely and is left out, as is one that isn't a note; read notes were handed over already. A
/// folder or file that can't be read is an error, not "no notes".
fn left(dir: &Path, carried: &[Carried]) -> std::io::Result<Vec<Left>> {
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
    let mut notes = Vec::new();
    for (id, path) in files {
        let bytes = std::fs::read(path)?;
        let note = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|file| serde_json::from_value::<Left>(file.get("left")?.clone()).ok());
        notes.extend(note.filter(|l| !l.text.trim().is_empty() && !carried.iter().any(|c| c.id == id && c.note == *l)));
    }
    Ok(notes)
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
    match left(dir, carried) {
        Ok(notes) => {
            clear(dir);
            if wanted { notes } else { Vec::new() }
        }
        Err(e) => {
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

/// Take back a waiting or initially memory-only note. An I/O error never means absence.
pub fn take_back(dir: &Path, id: u64) -> Result<bool, ToolError> {
    check_submission(dir, id)?;
    let read_path = read(dir, id);
    let returned = exists(&read_path)? && load_note(&read_path)?.returned;
    if was_read_checked(dir, id)? && !returned {
        return Ok(false);
    }
    let paths = [pending(dir, id), prompt(dir, id), read_path];
    for path in &paths {
        if exists(path)? {
            let _ = load_note(path)?;
        }
    }
    for path in paths {
        if path == read(dir, id) && !returned {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ToolError::io(path.display(), error)),
        }
    }
    Ok(true)
}

/// Readers in the current process must not treat a failed durable receipt as an unsent note.
pub(super) fn check_submission(dir: &Path, id: u64) -> Result<(), ToolError> {
    if exists(&sending(dir, id))? {
        return Err(uncertain(&sending(dir, id)));
    }
    let path = read(dir, id);
    if exists(&path)? {
        let saved = load_note(&path)?;
        if saved.prompt && !saved.returned {
            return Err(uncertain(&path));
        }
    }
    Ok(())
}

/// Claim a waiting note for the next prompt against the hook's atomic rename, retaining its
/// durable contents until acceptance. A note without any file is memory-only (its hand-over
/// write failed); a read marker belongs to the hook.
/// An I/O error must not be mistaken for ownership while a pending file can still be claimed.
pub(super) fn take_for_prompt(dir: &Path, id: u64) -> Result<bool, ToolError> {
    check_submission(dir, id)?;
    let pending = pending(dir, id);
    let prepared = prompt(dir, id);
    if exists(&pending)? {
        let _ = load_note(&pending)?;
        std::fs::rename(&pending, &prepared).map_err(|error| ToolError::io(pending.display(), error))?;
        return Ok(true);
    }
    if exists(&prepared)? {
        let _ = load_note(&prepared)?;
        return Ok(true);
    }
    let receipt = read(dir, id);
    if exists(&receipt)? {
        let saved = load_note(&receipt)?;
        if saved.returned {
            std::fs::rename(&receipt, &prepared).map_err(|error| ToolError::io(receipt.display(), error))?;
            return Ok(true);
        }
        return Ok(false);
    }
    Ok(true)
}

/// Persist uncertainty before calling the adapter. Only its explicit refusal may undo this.
pub(super) fn begin_prompt(dir: &Path, id: u64, questions: &[AskedQuestion]) -> Result<(), ToolError> {
    check_submission(dir, id)?;
    let path = prompt(dir, id);
    if !exists(&path)? {
        return Ok(()); // An initially memory-only note has no record to transfer.
    }
    let mut saved = load_note(&path)?;
    saved.version = 1;
    saved.prompt = true;
    saved.returned = false;
    saved.questions = questions.to_vec();
    save_note(&path, &saved)?;
    std::fs::rename(&path, sending(dir, id)).map_err(|error| ToolError::io(path.display(), error))
}

pub(super) fn refuse_prompt(dir: &Path, id: u64) -> Result<(), ToolError> {
    let path = sending(dir, id);
    match std::fs::rename(&path, prompt(dir, id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ToolError::io(path.display(), error).with_remediation(uncertain(&path).for_people())),
    }
}

/// Local acceptance is known, but the turn can still prove empty. Keep its full payload until
/// that outcome is settled; a failed receipt leaves a non-replayable sending record.
pub(super) fn accept_prompt(dir: &Path, id: u64) -> Result<(), ToolError> {
    let path = sending(dir, id);
    match std::fs::rename(&path, read(dir, id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ToolError::io(path.display(), error).with_remediation(uncertain(&path).for_people())),
    }
}

/// A nonempty completed turn consumed this prompt. Hook receipts remain until their own ack.
pub(super) fn finish_prompt(dir: &Path, id: u64) -> Result<(), ToolError> {
    if exists(&sending(dir, id))? {
        return Err(uncertain(&sending(dir, id)));
    }
    let path = read(dir, id);
    if exists(&path)? {
        let saved = load_note(&path)?;
        if saved.prompt && !saved.returned {
            std::fs::remove_file(&path).map_err(|error| ToolError::io(path.display(), error))?;
        }
    }
    Ok(())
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
    let _ = forget_checked(dir, id);
}

pub(super) fn forget_checked(dir: &Path, id: u64) -> Result<(), ToolError> {
    check_submission(dir, id)?;
    for path in [pending(dir, id), read(dir, id), prompt(dir, id)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ToolError::io(path.display(), error)),
        }
    }
    Ok(())
}

/// Start a run with no notes left over from an earlier one (ids restart with the process).
pub fn clear(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// For the agent's hook: claim every waiting note, oldest first, and return their texts. A note
/// another claimer (or "take back") got first is skipped.
pub fn claim(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut ids: Vec<u64> =
        entries.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).and_then(|n| n.parse::<u64>().ok())).collect();
    ids.sort_unstable();
    ids.into_iter()
        .filter_map(|id| {
            let note = load_note(&pending(dir, id)).ok()?;
            if note.id != id {
                return None;
            }
            std::fs::rename(pending(dir, id), read(dir, id)).ok()?;
            Some(note.text)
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
        let aside: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.path()).collect();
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
                begin_prompt(&dir, 7, &[]).unwrap();
                accept_prompt(&dir, 7).unwrap();
                assert!(recover(&dir, &[]).is_err(), "an accepted turn with an unknown outcome requires reconciliation");
                finish_prompt(&dir, 7).unwrap();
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
        accept_prompt(&dir, 8).unwrap();
        assert!(!dir.exists(), "acceptance does not invent a durable record for a memory-only note");
    }

    #[test]
    fn a_newer_note_format_is_neither_replayed_nor_rewritten() {
        let directory = tempfile::tempdir().unwrap();
        let dir = notes_dir(directory.path());
        hand_over(&dir, 1, "A future request", Some(&Left { text: "A future request".into(), ..Default::default() })).unwrap();
        let path = pending(&dir, 1);
        let mut document: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["version"] = serde_json::json!(2);
        let original = serde_json::to_vec(&document).unwrap();
        std::fs::write(&path, &original).unwrap();
        assert!(recover(&dir, &[]).is_err());
        assert!(take_back(&dir, 1).is_err());
        assert!(take_for_prompt(&dir, 1).is_err());
        assert!(claim(&dir).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn uncertain_submissions_block_recovery_until_refused_and_keep_the_complete_request() {
        let directory = tempfile::tempdir().unwrap();
        let dir = notes_dir(directory.path());
        let asked = AskedQuestion::new("Which part?".into(), "The header.".into(), true, "Fixture".into(), None, 0);
        let left = Left {
            text: "Make it blue".into(),
            shown: "Blue, please".into(),
            pictures: vec![PathBuf::from("pictures/header.png")],
            added: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(17)),
        };
        hand_over_with_questions(&dir, 7, "The header. Make it blue", Some(&left), std::slice::from_ref(&asked)).unwrap();
        assert!(take_for_prompt(&dir, 7).unwrap());
        begin_prompt(&dir, 7, std::slice::from_ref(&asked)).unwrap();
        let carried = Carried { id: 7, note: left.clone() };
        assert!(recover(&dir, std::slice::from_ref(&carried)).is_err(), "carried words cannot bypass unknown acceptance");
        assert!(claim(&dir).is_empty());
        assert!(take_back(&dir, 7).is_err(), "uncertain ownership cannot be withdrawn as a memory-only note");
        assert!(take_for_prompt(&dir, 7).is_err());
        assert!(sending(&dir, 7).is_file());
        refuse_prompt(&dir, 7).unwrap();
        let restored = recover(&dir, &[]).unwrap();
        assert_eq!(restored.waiting.len(), 1);
        assert_eq!(Carried::from(&restored.waiting[0]), carried);
        assert_eq!(restored.waiting[0].questions, [asked]);
        assert!(restored.read.is_empty());

        begin_prompt(&dir, 7, &restored.waiting[0].questions).unwrap();
        std::fs::create_dir(read(&dir, 7)).unwrap();
        assert!(accept_prompt(&dir, 7).is_err(), "a failed receipt reports its actual storage error");
        assert!(sending(&dir, 7).is_file(), "accepted data stays non-replayable even when its receipt cannot be written");
        std::fs::remove_dir(read(&dir, 7)).unwrap();
        assert!(recover(&dir, &[]).is_err(), "restoring storage access does not guess whether the adapter accepted");
        assert_eq!(load_note(&sending(&dir, 7)).unwrap().left.unwrap(), left);
    }

    #[test]
    fn a_failed_withdrawal_retains_its_record_and_an_absent_record_is_memory_only() {
        let directory = tempfile::tempdir().unwrap();
        let dir = notes_dir(directory.path());
        assert!(take_back(&dir, 19).unwrap(), "a note whose hand-over write failed may still be withdrawn");
        hand_over(&dir, 7, "Keep this", Some(&Left { text: "Keep this".into(), ..Default::default() })).unwrap();
        assert!(take_for_prompt(&dir, 7).unwrap());
        let kept = dir.join("kept-note");
        std::fs::rename(prompt(&dir, 7), &kept).unwrap();
        std::fs::create_dir(prompt(&dir, 7)).unwrap();
        assert!(take_back(&dir, 7).is_err(), "failed removal is not evidence that a note is absent");
        std::fs::remove_dir(prompt(&dir, 7)).unwrap();
        std::fs::rename(&kept, prompt(&dir, 7)).unwrap();
        assert_eq!(recover(&dir, &[]).unwrap().waiting.len(), 1);
        assert!(take_back(&dir, 7).unwrap());
        assert!(recover(&dir, &[]).unwrap().waiting.is_empty(), "a confirmed withdrawal cannot return after restart");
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
