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

use serde::{Deserialize, Serialize};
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

/// Leave a note for the builder's next step: `text` is what the agent's hook hands over.
pub fn hand_over(dir: &Path, id: u64, text: &str, left: Option<&Left>) -> Result<(), craft_anything_evidence::ToolError> {
    std::fs::create_dir_all(dir).map_err(|e| craft_anything_evidence::ToolError::io(dir.display(), e))?;
    let bytes = serde_json::to_vec(&serde_json::json!({"id": id, "text": text, "left": left}))
        .map_err(|e| craft_anything_evidence::ToolError::internal(e.to_string()))?;
    craft_anything_engine::project::write_atomic(&pending(dir, id), &bytes)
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

/// Take a note back before the builder read it: true when it was still waiting.
pub fn take_back(dir: &Path, id: u64) -> bool {
    std::fs::remove_file(pending(dir, id)).is_ok() || std::fs::remove_file(prompt(dir, id)).is_ok()
}

/// Claim a waiting note for the next prompt against the hook's atomic rename, retaining its
/// durable contents until acceptance. A note without any file is memory-only (its hand-over
/// write failed); a read marker belongs to the hook.
/// An I/O error must not be mistaken for ownership while a pending file can still be claimed.
pub(super) fn take_for_prompt(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {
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

/// Record local acceptance while the same project reservation still covers the send. A
/// receipt left behind by failed cleanup cannot be recovered as another waiting request.
pub(super) fn accept_prompt(dir: &Path, id: u64) -> Result<(), craft_anything_evidence::ToolError> {
    match std::fs::rename(prompt(dir, id), read(dir, id)) {
        Ok(()) => {
            let _ = std::fs::remove_file(read(dir, id));
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            // The adapter already accepted this note. If a damaged receipt blocks its rename,
            // remove the recoverable prompt rather than replaying the accepted request.
            let _ = std::fs::remove_file(prompt(dir, id));
            Err(craft_anything_evidence::ToolError::io(dir.display(), error))
        }
    }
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
    let _ = std::fs::remove_file(pending(dir, id));
    let _ = std::fs::remove_file(read(dir, id));
    let _ = std::fs::remove_file(prompt(dir, id));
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
            let text = std::fs::read(pending(dir, id)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())?;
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
    fn a_note_changes_hands_once_and_can_be_taken_back_until_then() {
        let d = tempfile::tempdir().unwrap();
        let dir = notes_dir(d.path());
        assert!(claim(&dir).is_empty(), "no folder, nothing to claim");
        hand_over(&dir, 2, "make the header blue", None).unwrap();
        hand_over(&dir, 10, "add a contact form", None).unwrap();
        hand_over(&dir, 3, "never mind the footer", None).unwrap();
        assert!(take_back(&dir, 3), "still waiting: it can be taken back");
        assert_eq!(claim(&dir), ["make the header blue", "add a contact form"], "oldest first, by number");
        assert!(was_read(&dir, 2) && was_read(&dir, 10) && !was_read(&dir, 3));
        assert!(!take_back(&dir, 2), "read notes can't be taken back");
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
                accept_prompt(&dir, 7).unwrap();
                assert!(take_left(&dir, true).is_empty(), "accepted prompts never replay after a restart");
            } else {
                assert_eq!(take_left(&dir, true), [note.clone()], "a restart retains the exact unaccepted request");
            }
        }
        hand_over(&dir, 7, &note.text, Some(&note)).unwrap();
        assert!(take_for_prompt(&dir, 7).unwrap());
        assert!(take_back(&dir, 7));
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
    fn the_hook_hands_the_notes_to_the_model_as_context() {
        assert!(hook_output(&[]).is_none(), "nothing printed when nothing waits");
        let out: serde_json::Value = serde_json::from_str(&hook_output(&["make it blue".into()]).unwrap()).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        let context = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(context.contains("- make it blue") && context.contains("applies to the work from here on"), "{context}");
    }
}
