//! A project's conversation, as data: what the person asked, what the builder did and said, its
//! checklist, questions and checks. It's kept in the project folder (`feed.json`); a rebuild run
//! appends to it as it goes (`ai::rebuild::feed`), and every client reads the same file.

use crate::inbox::{Inbox, Request, SubmissionStatus};
use crate::workspace::{CheckResult, Status, Step, Workspace};
use craft_anything_evidence::{ErrorCode, ToolError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::io::Write as _;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where the conversation is kept in the project folder.
pub const FEED_FILE: &str = "feed.json";
/// Stable coordination file in the already-owned inbox namespace. A root-level `feed.lock`
/// may be an older project's app file and must never become one of our records.
pub const FEED_LOCK: &str = "inbox/feed.lock";

/// The format written today (7 binds note rows to retained delivery identities; 6 binds saved
/// replies to delivery receipts; 5 stops open plan steps; 4 saves a dismissed plan; 3 saved pictures).
/// Unversioned files are a bare list. Older writers refuse a newer version instead of stripping
/// the identities that prevent a delivered note from appearing again.
pub const FEED_VERSION: u32 = 7;

/// What the person sent: as the feed shows it, and the pictures attached to it (their copies in
/// the project's `attachments/`).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum UserItem {
    /// No pictures: saved as a plain string, as every earlier feed was.
    Text(String),
    WithPictures {
        text: String,
        pictures: Vec<PathBuf>,
        /// Present only on a delivered note. An empty picture list is valid for this object form.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
    },
}

/// Display comparisons concern the person's words and pictures. Delivery identity is checked
/// separately through UserItem::delivery_id, never inferred from equal visible content.
impl PartialEq for UserItem {
    fn eq(&self, other: &Self) -> bool {
        self.text() == other.text() && self.pictures() == other.pictures()
    }
}

impl UserItem {
    pub fn new(text: String, pictures: Vec<PathBuf>) -> Self {
        if pictures.is_empty() { UserItem::Text(text) } else { UserItem::WithPictures { text, pictures, delivery: None } }
    }

    pub fn text(&self) -> &str {
        match self {
            UserItem::Text(text) | UserItem::WithPictures { text, .. } => text,
        }
    }

    /// A stable note identity, independent of its visible words and picture paths.
    pub fn delivery_id(&self) -> Option<&str> {
        match self {
            UserItem::Text(_) => None,
            UserItem::WithPictures { delivery, .. } => delivery.as_deref(),
        }
    }

    /// The copies in the project's `attachments/`, in the order they were attached (pictures and,
    /// under the same saved name, videos).
    pub fn pictures(&self) -> &[PathBuf] {
        match self {
            UserItem::Text(_) => &[],
            UserItem::WithPictures { pictures, .. } => pictures,
        }
    }
}

impl From<String> for UserItem {
    fn from(text: String) -> Self {
        UserItem::Text(text)
    }
}

/// One step of the builder's own checklist (from its TodoWrite list).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    /// What it says while doing this step ("Drawing the map").
    pub doing: String,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanStatus {
    Todo,
    Doing,
    Done,
    /// A run ended with the step still open: stopped, not done (#504).
    Stopped,
}

/// One entry in a project's activity feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FeedItem {
    /// The builder's checklist, kept up to date in place (shown pinned above the prompt box).
    Plan(Vec<PlanStep>),
    User(UserItem),
    Step {
        step: Step,
        text: String,
    },
    /// The agent's words (streamed).
    Agent {
        text: String,
        streaming: bool,
    },
    /// A run of tool calls, collapsed in Simple mode: (tool, finished ok?).
    Work {
        tools: Vec<(String, Option<bool>)>,
        notes: Vec<String>,
    },
    /// A question or approval; `answer` keeps the person's reply. For a receipt-bound row,
    /// display callers project delivery evidence before claiming that reply was delivered.
    Ask {
        request: Request,
        answer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submission: Option<String>,
    },
    Check(CheckResult),
    Error {
        message: String,
        remediation: Option<String>,
        /// A log with everything known about the failure, to open and inspect.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        log: Option<std::path::PathBuf>,
    },
    /// The person paused the run (not a failure); a message or Continue carries on.
    Paused,
    /// The person folded the plan card above the prompt box (#504). It marks the plan before it as
    /// hidden; the steps are kept, and a later run's checklist shows again.
    PlanDismissed,
}

/// The plan card to show: the checklist, unless the person folded it after it was last updated.
pub fn visible_plan(feed: &[FeedItem]) -> Option<&[PlanStep]> {
    let at = feed.iter().rposition(|i| matches!(i, FeedItem::Plan(_)))?;
    if feed[at + 1..].iter().any(|i| matches!(i, FeedItem::PlanDismissed)) {
        return None;
    }
    match &feed[at] {
        FeedItem::Plan(steps) => Some(steps.as_slice()),
        _ => None,
    }
}

/// Fold the plan card in a feed. Returns false when there's no plan to fold or it's folded already.
pub fn dismiss_plan(feed: &mut Vec<FeedItem>) -> bool {
    if visible_plan(feed).is_none() {
        return false;
    }
    feed.push(FeedItem::PlanDismissed);
    true
}

/// Fold the plan card in a project's saved conversation (the UI's write, while no run is going).
pub fn dismiss_plan_saved(ws: &Workspace) -> Result<bool, ToolError> {
    let mut feed = load_for_write(ws);
    let folded = dismiss_plan(&mut feed);
    if folded {
        save(&ws.root, &mut feed)?;
    }
    Ok(folded)
}

/// Mark a question or approval answered, with the words shown for the answer.
pub fn answered(feed: &mut [FeedItem], id: &str, shown: &str) {
    for item in feed {
        if let FeedItem::Ask { request, answer: a @ None, .. } = item
            && request.id == id
        {
            *a = Some(shown.to_string());
        }
    }
}

/// Bind a saved reply to its exact submission, including retries with changed words. Only
/// the inbox's persist-before-publish path should save this mutation.
pub fn submitted(feed: &mut [FeedItem], id: &str, shown: &str, submission: &str) {
    for item in feed {
        if let FeedItem::Ask { request, answer, submission: recorded } = item
            && request.id == id
        {
            *answer = Some(shown.into());
            *recorded = Some(submission.into());
        }
    }
}

/// A receipt remains after its visible row is cleared, so recovery cannot bring that row back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct NoteDelivery {
    id: String,
    user: UserItem,
    /// This note was included in an initial request's row rather than having its own row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    covered_by: Option<String>,
}

/// The saved file keeps note receipts and their identified rows in the same atomic replacement.
/// Earlier files had only version and items, or were the bare list.
#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    items: Vec<FeedItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    note_deliveries: Vec<NoteDelivery>,
}

/// A writer retains the result of its original read, so a fallback cannot overwrite a file
/// that becomes readable later. Read-only callers use `load`.
#[derive(Debug, Clone)]
pub struct LoadedFeed {
    items: Vec<FeedItem>,
    note_deliveries: Vec<NoteDelivery>,
    not_loaded: Option<ToolError>,
    damaged: Option<Vec<u8>>,
    identity: Option<crate::workspace::ProjectIdentity>,
}

impl LoadedFeed {
    pub fn identity(&self) -> Result<&crate::workspace::ProjectIdentity, ToolError> {
        self.identity.as_ref().ok_or_else(crate::workspace::lifecycle::changed)
    }

    /// Check this snapshot's display identity, including covered notes and cleared rows.
    /// A matching receipt does not establish adapter acceptance or change the saved note state.
    pub fn has_note(&self, id: &str, user: &UserItem) -> Result<bool, ToolError> {
        if let Some(error) = &self.not_loaded {
            return Err(error.clone());
        }
        validate_note_deliveries(&self.items, &self.note_deliveries)?;
        if id.is_empty() || user.delivery_id().is_some_and(|delivery| delivery != id) {
            return Err(note_delivery_error());
        }
        match self.note_deliveries.iter().find(|saved| saved.id == id) {
            Some(saved) if &saved.user == user => Ok(true),
            Some(_) => Err(note_delivery_error()),
            None => Ok(false),
        }
    }

    /// Record one note's display identity. Equal words with different ids are separate requests;
    /// retrying the same id is harmless, including after its row was cleared. Callers must still
    /// save and check the result. This receipt does not prove that the adapter accepted a prompt.
    pub fn record_note(&mut self, id: &str, user: UserItem) -> Result<bool, ToolError> {
        if self.has_note(id, &user)? {
            return Ok(false);
        }
        let user = UserItem::new(user.text().to_owned(), user.pictures().to_vec());
        self.items.push(FeedItem::User(UserItem::WithPictures {
            text: user.text().to_owned(),
            pictures: user.pictures().to_vec(),
            delivery: Some(id.to_owned()),
        }));
        self.note_deliveries.push(NoteDelivery { id: id.to_owned(), user, covered_by: None });
        Ok(true)
    }

    /// Record that a note is displayed within an already recorded initial request. The row
    /// and covering receipts can be saved together before submission; they do not establish
    /// adapter acceptance. No extra row is appended, and a retry keeps its first saved association.
    pub fn cover_note(&mut self, id: &str, user: UserItem, request: &str) -> Result<bool, ToolError> {
        if let Some(error) = &self.not_loaded {
            return Err(error.clone());
        }
        validate_note_deliveries(&self.items, &self.note_deliveries)?;
        if id.is_empty()
            || id == request
            || user.delivery_id().is_some_and(|delivery| delivery != id)
            || !self.note_deliveries.iter().any(|saved| saved.id == request && saved.covered_by.is_none())
        {
            return Err(note_delivery_error());
        }
        let user = UserItem::new(user.text().to_owned(), user.pictures().to_vec());
        if let Some(saved) = self.note_deliveries.iter().find(|saved| saved.id == id) {
            return if saved.user == user { Ok(false) } else { Err(note_delivery_error()) };
        }
        self.note_deliveries.push(NoteDelivery { id: id.to_owned(), user, covered_by: Some(request.to_owned()) });
        Ok(true)
    }
}

impl Deref for LoadedFeed {
    type Target = Vec<FeedItem>;

    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

impl DerefMut for LoadedFeed {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.items
    }
}

const MAX_FEED_BYTES: u64 = 64 * 1024 * 1024;
const DAMAGED_NOTICE: &str = "This project's saved conversation is damaged. Showing the history kept in the project.";
const BACKUP_DIR: &str = "feed-recovery";
static BACKUP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Absence must be established separately: a dangling symlink is still an existing entry.
fn read_previous(path: &Path) -> Result<Option<Vec<u8>>, ToolError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ToolError::io(path.display(), e)),
        Ok(_) => {}
    }
    craft_anything_platform::fs::read_file_capped(path, MAX_FEED_BYTES).map(Some).map_err(|error| {
        if error.code == ErrorCode::OverLimit {
            error.with_remediation("The original is unchanged. Keep a copy before restoring a smaller conversation, then reopen the project.")
        } else {
            error
        }
    })
}

/// Parse the bytes once. Inspect the version before converting the already parsed value into
/// items, including when a future version's items are no longer readable by this build.
fn decode(bytes: &[u8]) -> Result<Option<Saved>, ToolError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else { return Ok(None) };
    if value.is_array() {
        let Ok(items) = serde_json::from_value::<Vec<FeedItem>>(value) else { return Ok(None) };
        validate_note_deliveries(&items, &[])?;
        return Ok(Some(Saved { version: 0, items, note_deliveries: Vec::new() }));
    }
    let Some(version) = value.get("version").and_then(Value::as_u64) else { return Ok(None) };
    if version > u64::from(FEED_VERSION) {
        return Err(ToolError::unsupported("This project's conversation was saved by a newer Craft Anything, so it isn't changed.")
            .with_remediation("Update Craft Anything and reopen the project to keep its conversation up to date."));
    }
    let Ok(items) = serde_json::from_value::<Vec<FeedItem>>(value["items"].take()) else { return Ok(None) };
    let note_deliveries = match value.get("note_deliveries") {
        Some(value) => serde_json::from_value::<Vec<NoteDelivery>>(value.clone()).map_err(|_| note_delivery_error())?,
        None => Vec::new(),
    };
    validate_note_deliveries(&items, &note_deliveries)?;
    Ok(Some(Saved { version: version as u32, items, note_deliveries }))
}

fn note_delivery_error() -> ToolError {
    ToolError::new(ErrorCode::FileChanged, "The conversation's note delivery identity conflicts with its saved words, rows or covering request.")
        .with_remediation("Reopen the project and keep the original conversation before repairing the conflicting delivery record.")
}

fn note_row_id(item: &FeedItem) -> Option<&str> {
    match item {
        FeedItem::User(user) => user.delivery_id(),
        _ => None,
    }
}

/// An absent row is a deliberate tombstone; a row with no matching receipt is never proof of
/// delivery. Reusing an id for different words or attaching it to two rows is refused.
fn validate_note_deliveries(items: &[FeedItem], deliveries: &[NoteDelivery]) -> Result<(), ToolError> {
    let mut known = std::collections::HashMap::new();
    for delivery in deliveries {
        if delivery.id.is_empty() || delivery.user.delivery_id().is_some() || known.insert(delivery.id.as_str(), delivery).is_some() {
            return Err(note_delivery_error());
        }
    }
    for delivery in deliveries {
        if let Some(request) = &delivery.covered_by
            && (request == &delivery.id || known.get(request.as_str()).is_none_or(|saved| saved.covered_by.is_some()))
        {
            return Err(note_delivery_error());
        }
    }
    let mut rows = HashSet::new();
    for item in items {
        let FeedItem::User(user) = item else { continue };
        let Some(id) = user.delivery_id() else { continue };
        if !rows.insert(id) || known.get(id).is_none_or(|saved| saved.covered_by.is_some() || &saved.user != user) {
            return Err(note_delivery_error());
        }
    }
    Ok(())
}

/// Merge under the feed lock. Either writer may have cleared rows it already knew, so their
/// receipts survive without reviving those rows. New rows follow persisted delivery order,
/// followed by this writer's new notes; ordinary equal-content User rows are never deduplicated.
fn merge_note_deliveries(
    items: &mut Vec<FeedItem>,
    deliveries: &mut Vec<NoteDelivery>,
    saved_items: &[FeedItem],
    saved_deliveries: &[NoteDelivery],
) -> Result<(), ToolError> {
    validate_note_deliveries(items, deliveries)?;
    validate_note_deliveries(saved_items, saved_deliveries)?;
    let saved_ids: HashSet<_> = saved_deliveries.iter().map(|delivery| delivery.id.clone()).collect();
    let local_payloads: std::collections::HashMap<_, _> = deliveries.iter().map(|delivery| (delivery.id.as_str(), &delivery.user)).collect();
    for saved in saved_deliveries {
        if local_payloads.get(saved.id.as_str()).is_some_and(|local| *local != &saved.user) {
            return Err(note_delivery_error());
        }
    }
    let local_rows: HashSet<_> = items.iter().filter_map(note_row_id).map(str::to_owned).collect();
    let saved_rows: HashSet<_> = saved_items.iter().filter_map(note_row_id).map(str::to_owned).collect();
    // A local covered note is not a request to clear an independently persisted standalone
    // row. Conversely, an already saved covering association suppresses a stale standalone
    // retry just as a saved clear does. The first persisted association wins.
    let cleared: HashSet<_> = deliveries
        .iter()
        .filter(|delivery| delivery.covered_by.is_none() && !local_rows.contains(&delivery.id))
        .chain(saved_deliveries.iter().filter(|delivery| delivery.covered_by.is_some() || !saved_rows.contains(&delivery.id)))
        .map(|delivery| delivery.id.clone())
        .collect();
    let ordered = saved_items
        .iter()
        .filter(|item| note_row_id(item).is_some_and(|id| !cleared.contains(id)))
        .chain(items.iter().filter(|item| note_row_id(item).is_some_and(|id| !saved_ids.contains(id) && !cleared.contains(id))))
        .cloned()
        .collect::<Vec<_>>();
    let mut ordered = ordered.into_iter();
    let mut merged = Vec::with_capacity(items.len());
    let mut last_note = None;
    for item in std::mem::take(items) {
        if let Some(id) = note_row_id(&item) {
            if !cleared.contains(id)
                && let Some(note) = ordered.next()
            {
                merged.push(note);
                last_note = Some(merged.len());
            }
        } else {
            merged.push(item);
        }
    }
    // Keep this writer's non-note events in order. Additional notes go at its last note slot,
    // or at the end when it had not seen any delivered notes yet.
    let after = last_note.unwrap_or(merged.len());
    merged.splice(after..after, ordered);
    *items = merged;
    let mut receipts = saved_deliveries.to_vec();
    receipts.extend(deliveries.iter().filter(|delivery| !saved_ids.contains(&delivery.id)).cloned());
    *deliveries = receipts;
    validate_note_deliveries(items, deliveries)
}

/// The feed for a project: what was saved, else rebuilt from its manifest. Questions still
/// waiting in its inbox are always there.
pub fn load(ws: &Workspace) -> Vec<FeedItem> {
    load_for_write(ws).items
}

/// Read a conversation for display on a worker. Saved staged replies stay in writer data,
/// but only matching publication evidence lets a card say the answer was delivered.
pub fn for_display(ws: &Workspace) -> Vec<FeedItem> {
    for_display_with(ws, |notice| notice.english())
}

/// Read the same delivery projection with client-specific display wording. CLI and MCP use
/// the English default; the UI translates these notices without changing stored feed data.
pub fn for_display_with(ws: &Workspace, notice: impl FnMut(DeliveryNotice<'_>) -> String) -> Vec<FeedItem> {
    if let Err(error) = ws.identity().and_then(|identity| identity.check_read(&ws.root)) {
        return blocked_read(ws, error).items;
    }
    let mut items = load(ws);
    project_deliveries_with(&ws.root, &mut items, notice);
    match ws.identity().and_then(|identity| identity.check_read(&ws.root)) {
        Ok(()) => items,
        Err(error) => blocked_read(ws, error).items,
    }
}

/// Transient delivery wording, kept separate from the person's question and reply so clients
/// can translate a stable template before inserting those literal values.
pub enum DeliveryNotice<'a> {
    Unconfirmed { question: &'a str, reply: &'a str },
    Retry,
    ReadFailed { reason: &'a str },
}

impl DeliveryNotice<'_> {
    fn english(self) -> String {
        match self {
            Self::Unconfirmed { question, reply } => format!("Your reply to ‘{question}’ is saved, but its delivery isn't confirmed: {reply}"),
            Self::Retry => "Retry these words while the question is still waiting. If it has ended, keep them for your next message.".into(),
            Self::ReadFailed { reason } => format!("Delivery status couldn't be confirmed: {reason}"),
        }
    }
}

/// Project delivery evidence onto a fresh clone of writer data. This performs filesystem I/O;
/// live UI callers run it on a worker, never while drawing or holding their feed mutex.
pub fn project_deliveries(root: &Path, items: &mut Vec<FeedItem>) {
    project_deliveries_with(root, items, |notice| notice.english());
}

/// Delivery projection with translated display-only notices, using the same publication
/// evidence and waiting-request decisions as the English default.
pub fn project_deliveries_with(root: &Path, items: &mut Vec<FeedItem>, mut notice: impl FnMut(DeliveryNotice<'_>) -> String) {
    let inbox = Inbox::new(root.join("inbox"));
    let mut notices = Vec::new();
    let mut withdrawn_rows = Vec::new();
    for (index, item) in items.iter_mut().enumerate() {
        let FeedItem::Ask { request, answer, submission: Some(submission) } = item else { continue };
        let Some(shown) = answer.as_ref() else { continue };
        let status = inbox.submission_status(&request.id, submission);
        if matches!(status, Ok(SubmissionStatus::Delivered)) {
            continue;
        }
        let withdrawn = matches!(status, Ok(SubmissionStatus::Withdrawn));
        let guidance = match status {
            Err(error) => notice(DeliveryNotice::ReadFailed { reason: &error.for_people() }),
            _ => notice(DeliveryNotice::Retry),
        };
        notices.push(FeedItem::Error {
            message: notice(DeliveryNotice::Unconfirmed { question: &request.title, reply: shown }),
            remediation: Some(guidance),
            log: None,
        });
        *answer = None;
        if withdrawn {
            withdrawn_rows.push(index);
        }
    }
    let pending = inbox.pending();
    // A withdrawn question keeps its saved words in the notice, not an answerable old card.
    // Absence from a best-effort pending read is not evidence that the request ended.
    for index in withdrawn_rows.into_iter().rev() {
        items.remove(index);
    }
    // A historical or failed submission must not hide a request that is still waiting.
    for request in pending {
        if !items.iter().any(|item| matches!(item, FeedItem::Ask { request: shown, answer: None, .. } if shown.id == request.id)) {
            items.push(FeedItem::Ask { request, answer: None, submission: None });
        }
    }
    // Keep the most recent run event last. A display-only delivery notice must not look like
    // the error that explains a later Finished event when live events are folded into this copy.
    if !notices.is_empty() {
        notices.append(items);
        *items = notices;
    }
}

/// Load a conversation for later edits. A read failure stays read-only until the project is
/// loaded again. Readable damaged bytes are retained for the required backup before saving.
pub fn load_for_write(ws: &Workspace) -> LoadedFeed {
    if let Err(error) = ws.identity().and_then(|identity| identity.check_read(&ws.root)) {
        return blocked_read(ws, error);
    }
    let loaded = read_feed(ws);
    match ws.identity().and_then(|identity| identity.check_read(&ws.root)) {
        Ok(()) => loaded,
        Err(error) => blocked_read(ws, error),
    }
}

fn blocked_read(ws: &Workspace, error: ToolError) -> LoadedFeed {
    LoadedFeed {
        items: vec![
            FeedItem::User(UserItem::new(ws.manifest.request.clone(), Vec::new())),
            FeedItem::Error { message: error.message.clone(), remediation: error.remediation.clone(), log: None },
        ],
        note_deliveries: Vec::new(),
        not_loaded: Some(error),
        damaged: None,
        identity: ws.identity().ok().cloned(),
    }
}

/// Load while an answer or another compound operation already owns the lifecycle reservation.
pub fn load_for_write_reserved(ws: &Workspace, guard: &crate::workspace::ProjectGuard) -> LoadedFeed {
    match ws.identity().and_then(|identity| guard.check(identity)) {
        Ok(()) => read_feed(ws),
        Err(error) => blocked_read(ws, error),
    }
}

fn read_feed(ws: &Workspace) -> LoadedFeed {
    let identity = ws.identity().ok().cloned();
    let loaded = read_previous(&ws.root.join(FEED_FILE)).and_then(|previous| match previous {
        None => Ok((history(ws), Vec::new(), None)),
        Some(bytes) => match decode(&bytes)? {
            Some(saved) => Ok((saved.items, saved.note_deliveries, None)),
            None => {
                let mut items = history(ws);
                items.insert(
                    0,
                    FeedItem::Error {
                        message: DAMAGED_NOTICE.into(),
                        remediation: Some("The original is unchanged. A complete copy will be kept before saving a new conversation.".into()),
                        log: None,
                    },
                );
                Ok((items, Vec::new(), Some(bytes)))
            }
        },
    });
    let (mut feed, note_deliveries, damaged) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            let mut items = history(ws);
            items.insert(
                0,
                FeedItem::Error {
                    message: format!("This project's conversation couldn't be loaded: {}", error.message),
                    remediation: Some(
                        error
                            .remediation
                            .clone()
                            .unwrap_or_else(|| "The original is unchanged. Make it readable, then reopen the project before saving.".into()),
                    ),
                    log: None,
                },
            );
            return LoadedFeed { items, note_deliveries: Vec::new(), not_loaded: Some(error), damaged: None, identity };
        }
    };
    // Nothing is streaming any more after a restart.
    for item in &mut feed {
        if let FeedItem::Agent { streaming, .. } = item {
            *streaming = false;
        }
    }
    let shown: HashSet<String> = feed.iter().filter_map(|i| if let FeedItem::Ask { request, .. } = i { Some(request.id.clone()) } else { None }).collect();
    feed.extend(Inbox::new(ws.inbox_dir()).pending().into_iter().filter(|r| !shown.contains(&r.id)).map(|request| FeedItem::Ask {
        request,
        answer: None,
        submission: None,
    }));
    LoadedFeed { items: feed, note_deliveries, not_loaded: None, damaged, identity }
}

/// A feed rebuilt from what a project saved: the request, the checks, the agent's last words,
/// and anything still waiting for an answer.
pub fn history(ws: &Workspace) -> Vec<FeedItem> {
    let m = &ws.manifest;
    let mut feed = vec![FeedItem::User(UserItem::new(m.request.clone(), Vec::new()))];
    feed.extend(m.checks.iter().cloned().map(FeedItem::Check));
    if !m.last_reply.is_empty() {
        feed.push(FeedItem::Agent { text: m.last_reply.clone(), streaming: false });
    }
    if matches!(m.status, Status::NeedsYou) && !m.note.is_empty() {
        feed.push(FeedItem::Error { message: m.note.clone(), remediation: None, log: None });
    }
    feed.extend(Inbox::new(ws.inbox_dir()).pending().into_iter().map(|request| FeedItem::Ask { request, answer: None, submission: None }));
    feed
}

/// Write the feed into the project folder (only one that exists; never creates one). A feed
/// saved by a newer Craft Anything is never written over (docs/file-formats.md).
pub fn save(root: &Path, feed: &mut LoadedFeed) -> Result<(), ToolError> {
    save_with_limit(root, feed, MAX_FEED_BYTES)
}

fn save_with_limit(root: &Path, feed: &mut LoadedFeed, max_bytes: u64) -> Result<(), ToolError> {
    if let Some(error) = &feed.not_loaded {
        return Err(error.clone());
    }
    feed.identity()?.check_directory(root)?;
    let guard = feed.identity()?.reserve()?;
    save_reserved_with_limit(root, feed, max_bytes, &guard)
}

/// Persist under the caller's lifecycle reservation without acquiring it again.
pub fn save_reserved(root: &Path, feed: &mut LoadedFeed, guard: &crate::workspace::ProjectGuard) -> Result<(), ToolError> {
    save_reserved_with_limit(root, feed, MAX_FEED_BYTES, guard)
}

fn save_reserved_with_limit(root: &Path, feed: &mut LoadedFeed, max_bytes: u64, project: &crate::workspace::ProjectGuard) -> Result<(), ToolError> {
    if let Some(error) = &feed.not_loaded {
        return Err(error.clone());
    }
    feed.identity()?.check_directory(root)?;
    project.check(feed.identity()?)?;
    // This stable file is never removed by saving. A submitter already owns its request lock;
    // nothing inside this guard may acquire a request lock (request → feed, never the reverse).
    let _guard = lock_feed(root)?;
    let path = root.join(FEED_FILE);
    let previous = read_previous(&path)?;
    if let Some(original) = &feed.damaged
        && previous.as_deref() != Some(original.as_slice())
    {
        return Err(ToolError::new(ErrorCode::FileChanged, "The damaged conversation changed before it could be saved.")
            .with_remediation("Reopen the project to read the current conversation. Nothing was written."));
    }
    let mut items = feed.items.clone();
    let mut note_deliveries = feed.note_deliveries.clone();
    validate_note_deliveries(&items, &note_deliveries)?;
    let damaged = match previous {
        Some(bytes) => match decode(&bytes)? {
            Some(saved) => {
                merge_note_deliveries(&mut items, &mut note_deliveries, &saved.items, &saved.note_deliveries)?;
                merge_submissions(root, &mut items, saved.items)?;
                None
            }
            None => Some(bytes),
        },
        None => None,
    };
    let backup = damaged.as_ref().map(|_| unused_backup_path(root)).transpose()?;
    if let Some(backup) = &backup {
        let notice =
            FeedItem::Error { message: DAMAGED_NOTICE.into(), remediation: Some(format!("The complete original is kept at {}.", backup.display())), log: None };
        if let Some(item) = items.iter_mut().find(|item| matches!(item, FeedItem::Error { message, .. } if message == DAMAGED_NOTICE)) {
            *item = notice;
        } else {
            items.insert(0, notice);
        }
    }
    let saved = Saved { version: FEED_VERSION, items, note_deliveries };
    let json = serde_json::to_vec(&saved).map_err(|e| ToolError::internal(e.to_string()))?;
    if json.len() as u64 > max_bytes {
        return Err(ToolError::new(ErrorCode::OverLimit, "The conversation is too large to save safely. Its saved file is unchanged."));
    }
    if let Some((backup, bytes)) = backup.as_ref().zip(damaged.as_ref()) {
        keep_damaged(root, backup, bytes)?;
    }
    crate::project::write_atomic(&path, &json)?;
    #[cfg(unix)]
    std::fs::File::open(root).and_then(|file| file.sync_all()).map_err(|error| ToolError::io(root.display(), error))?;
    // A failed directory sync leaves the caller's receipt snapshot unchanged. It must retry
    // persistence rather than treating an in-memory id as a successful durable write.
    feed.items = saved.items;
    feed.note_deliveries = saved.note_deliveries;
    feed.damaged = None;
    Ok(())
}

/// Choose a name without writing anything, so the final notice fits the save limit before a
/// recovery copy is made. The writer still uses `create_new` if another process takes the name.
fn unused_backup_path(root: &Path) -> Result<PathBuf, ToolError> {
    let dir = root.join(BACKUP_DIR);
    for _ in 0..64 {
        let id = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("feed-{}-{id}.json", std::process::id()));
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Ok(_) => continue,
            Err(error) => return Err(ToolError::io(path.display(), error)),
        }
    }
    Err(ToolError::new(ErrorCode::FileError, "Couldn't reserve a new conversation recovery copy. The original is unchanged."))
}

/// Keep one new, private copy. These are personal recovery files: never overwrite or delete an
/// existing entry, including a partial copy left by a failed write.
fn keep_damaged(root: &Path, path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let dir = root.join(BACKUP_DIR);
    match std::fs::create_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(&dir).map_err(|e| ToolError::io(dir.display(), e))?.is_dir() {
                return Err(ToolError::invalid(format!("{} is not a recovery folder", dir.display())));
            }
        }
        Err(error) => return Err(ToolError::io(dir.display(), error)),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| ToolError::io(path.display(), error))?;
    file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| {
        ToolError::io(path.display(), e).with_remediation("The original conversation is unchanged. The incomplete copy is kept at the reported path.")
    })?;
    #[cfg(unix)]
    for parent in [&dir, root] {
        std::fs::File::open(parent).and_then(|file| file.sync_all()).map_err(|e| ToolError::io(parent.display(), e))?;
    }
    Ok(())
}

/// Record an answer given while no run is going (straight into the saved feed). `request` is the
/// question, taken before it was answered: one the saved conversation doesn't have yet (posted
/// from outside a run) is added with its answer, rather than lost once it stops waiting (#176).
pub fn record_answer(ws: &Workspace, request: &Request, shown: &str) -> Result<(), ToolError> {
    let guard = ws.reserve()?;
    let mut feed = load_for_write_reserved(ws, &guard);
    if !feed.iter().any(|i| matches!(i, FeedItem::Ask { request: r, .. } if r.id == request.id)) {
        feed.push(FeedItem::Ask { request: request.clone(), answer: None, submission: None });
    }
    answered(&mut feed, &request.id, shown);
    save_reserved(&ws.root, &mut feed, &guard)
}

/// Persist the exact reply while the inbox owns its request lock. Failure is returned before
/// answer publication, so the waiting agent cannot consume words that were never saved.
pub(crate) fn record_submission(
    ws: &Workspace,
    request: &Request,
    shown: &str,
    submission: &str,
    guard: &crate::workspace::ProjectGuard,
) -> Result<(), ToolError> {
    let mut feed = load_for_write_reserved(ws, guard);
    if !feed.iter().any(|item| matches!(item, FeedItem::Ask { request: current, .. } if current.id == request.id)) {
        feed.push(FeedItem::Ask { request: request.clone(), answer: None, submission: None });
    }
    submitted(&mut feed, &request.id, shown, submission);
    save_reserved(&ws.root, &mut feed, guard)
}

fn lock_feed(root: &Path) -> Result<std::fs::File, ToolError> {
    let inbox = root.join("inbox");
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        directory.mode(0o700);
    }
    // `inbox` was already reserved in older projects. Create only this record directory:
    // a missing project root must remain missing, and a linked inbox must not be followed.
    match directory.create(&inbox) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(ToolError::io(inbox.display(), error)),
    }
    let metadata = std::fs::symlink_metadata(&inbox).map_err(|error| ToolError::io(inbox.display(), error))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(ToolError::invalid("This project's inbox isn't a regular directory. Its conversation was not saved."));
    }
    let path = root.join(FEED_LOCK);
    let file = craft_anything_platform::fs::open_lock_file(&path, true)?;
    let started = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < std::time::Duration::from_secs(2) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(ToolError::new(ErrorCode::TimedOut, "Another writer is saving this project's conversation.")
                    .with_remediation("Keep your reply and retry after that save finishes."));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(ToolError::io(path.display(), error)),
        }
    }
}

/// Merge only receipt-bound answers, under the feed lock. Independent requests may have
/// loaded the same old feed; each save must retain the other one's already persisted words.
fn merge_submissions(root: &Path, items: &mut Vec<FeedItem>, saved: Vec<FeedItem>) -> Result<(), ToolError> {
    let inbox = Inbox::new(root.join("inbox"));
    for item in saved {
        let FeedItem::Ask { request, submission: Some(saved_id), .. } = &item else { continue };
        let Some(local) = items.iter_mut().find(|item| matches!(item, FeedItem::Ask { request: local, .. } if local.id == request.id)) else {
            items.push(item);
            continue;
        };
        let FeedItem::Ask { submission: local_id, .. } = local else { continue };
        if local_id.as_ref().is_none_or(|local_id| local_id == saved_id) {
            *local = item;
            continue;
        }
        let current = inbox.current_submission(&request.id)?;
        if current == *local_id {
            continue;
        }
        // A different staged receipt can belong to a retry whose feed save failed. It does
        // not supersede the reply already on disk. Keep that reply while retaining this
        // writer's other events, rather than making every later save fail on its stale row.
        *local = item;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::RequestKind;
    use crate::workspace::TargetRef;

    // Existing format fixtures seed a writable value directly. Production writers retain load state.
    fn save(root: &Path, items: &[FeedItem]) -> Result<(), ToolError> {
        super::save(
            root,
            &mut LoadedFeed {
                items: items.to_vec(),
                note_deliveries: Vec::new(),
                not_loaded: None,
                damaged: None,
                identity: Some(Workspace::open(root)?.identity()?.clone()),
            },
        )
    }

    fn note_ids(items: &[FeedItem]) -> Vec<&str> {
        items.iter().filter_map(note_row_id).collect()
    }

    #[test]
    fn note_deliveries_bind_equal_words_to_distinct_rows_and_retry_once() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let words = UserItem::new("The same words".into(), Vec::new());
        let mut feed = load_for_write(&ws);
        feed.push(FeedItem::User(words.clone()));
        assert!(!feed.has_note("z-first", &words).unwrap(), "same words alone are not a note receipt");
        assert!(feed.has_note("", &words).is_err());
        assert!(feed.record_note("z-first", words.clone()).unwrap());
        assert!(feed.record_note("a-second", words.clone()).unwrap());
        super::save(&ws.root, &mut feed).unwrap();

        let mut restored = load_for_write(&ws);
        assert_eq!(note_ids(&restored), ["z-first", "a-second"], "delivery order is not id sort order");
        assert_eq!(restored.iter().filter(|item| matches!(item, FeedItem::User(user) if user == &words)).count(), 3);
        assert!(restored.has_note("z-first", &words).unwrap());
        assert!(restored.has_note("z-first", &UserItem::new("Changed".into(), Vec::new())).is_err());
        assert!(!restored.record_note("z-first", words.clone()).unwrap());
        assert_eq!(restored.record_note("z-first", UserItem::new("Changed".into(), Vec::new())).unwrap_err().code, ErrorCode::FileChanged);
        assert!(restored.record_note("z-first", UserItem::new(words.text().into(), vec![PathBuf::from("picture.png")])).is_err());
        super::save(&ws.root, &mut restored).unwrap();
        assert_eq!(note_ids(&load(&ws)), ["z-first", "a-second"]);

        let raw: Value = serde_json::from_slice(&std::fs::read(ws.root.join(FEED_FILE)).unwrap()).unwrap();
        assert_eq!(raw["version"], 7);
        assert_eq!(raw["note_deliveries"][0]["id"], "z-first");
        let row = raw["items"].as_array().unwrap().iter().find(|row| row["User"]["delivery"] == "z-first").unwrap();
        let decoded: UserItem = serde_json::from_value(row["User"].clone()).unwrap();
        assert_eq!(decoded.delivery_id(), Some("z-first"), "untagged decoding must not strip the identity");
        assert_eq!(decoded, words, "display equality ignores delivery bookkeeping");
        assert!(decoded.pictures().is_empty(), "a delivered text note needs no pictures");
    }

    #[test]
    fn stale_note_writers_merge_identified_rows_in_persisted_order() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let words = UserItem::new("Same request".into(), vec![PathBuf::from("attachments/request.png")]);
        let mut seed = load_for_write(&ws);
        seed.push(FeedItem::User(words.clone()));
        super::save(&ws.root, &mut seed).unwrap();
        let mut earlier = load_for_write(&ws);
        let mut later = load_for_write(&ws);
        let mut unaware = load_for_write(&ws);
        // Both writers start from the same snapshot; preparation order differs from commit order.
        later.record_note("a-later", words.clone()).unwrap();
        earlier.record_note("z-earlier", words.clone()).unwrap();
        super::save(&ws.root, &mut earlier).unwrap();
        super::save(&ws.root, &mut later).unwrap();
        assert_eq!(note_ids(&later), ["z-earlier", "a-later"]);
        assert_eq!(
            later.iter().filter(|item| matches!(item, FeedItem::User(user) if user == &words)).count(),
            3,
            "an unrelated identical User row and both note identities survive"
        );

        let event = FeedItem::Agent { text: "An older writer's later update".into(), streaming: false };
        unaware.push(event.clone());
        super::save(&ws.root, &mut unaware).unwrap();
        earlier.push(FeedItem::Step { step: Step::Build, text: "Still working".into() });
        super::save(&ws.root, &mut earlier).unwrap();
        assert_eq!(note_ids(&load(&ws)), ["z-earlier", "a-later"]);
        assert_eq!(note_ids(&earlier), ["z-earlier", "a-later"]);
        assert!(unaware.contains(&event));
        assert_eq!(earlier.iter().filter(|item| matches!(item, FeedItem::User(user) if user == &words)).count(), 3);
    }

    #[test]
    fn cleared_note_rows_keep_tombstones_against_stale_writers_and_recovery() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let words = UserItem::new("Keep the decision".into(), Vec::new());
        let mut unaware = load_for_write(&ws);
        let mut writer = load_for_write(&ws);
        writer.record_note("old-note", words.clone()).unwrap();
        super::save(&ws.root, &mut writer).unwrap();
        let mut stale_row = load_for_write(&ws);
        let mut cleared = load_for_write(&ws);
        cleared.clear();
        super::save(&ws.root, &mut cleared).unwrap();
        assert!(load(&ws).is_empty());

        for stale in [&mut stale_row, &mut unaware] {
            stale.push(FeedItem::Agent { text: "A later non-note update".into(), streaming: false });
            super::save(&ws.root, stale).unwrap();
            assert!(note_ids(&load(&ws)).is_empty(), "neither a known row nor an unseen tombstone can revive a cleared delivery");
        }
        let mut recovered = load_for_write(&ws);
        assert!(recovered.has_note("old-note", &words).unwrap(), "a cleared row retains its display identity");
        assert!(!recovered.record_note("old-note", words.clone()).unwrap(), "recovery recognizes the cleared delivery");
        assert!(recovered.record_note("new-note", words.clone()).unwrap(), "equal new words remain a new request");
        super::save(&ws.root, &mut recovered).unwrap();
        assert_eq!(note_ids(&load(&ws)), ["new-note"]);
        assert_eq!(load(&ws).iter().filter(|item| matches!(item, FeedItem::User(user) if user == &words)).count(), 1);
        assert_eq!(recovered.note_deliveries.iter().map(|delivery| delivery.id.as_str()).collect::<Vec<_>>(), ["old-note", "new-note"]);
    }

    #[test]
    fn conflicting_or_failed_note_saves_do_not_publish_a_receipt() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        let mut conflict = load_for_write(&ws);
        let mut first = load_for_write(&ws);
        first.record_note("one-id", UserItem::new("First words".into(), Vec::new())).unwrap();
        super::save(&ws.root, &mut first).unwrap();
        let before = std::fs::read(&path).unwrap();
        conflict.record_note("one-id", UserItem::new("Different words".into(), Vec::new())).unwrap();
        assert_eq!(super::save(&ws.root, &mut conflict).unwrap_err().code, ErrorCode::FileChanged);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let user = UserItem::new("Not saved yet".into(), Vec::new());
        let mut blocked = load_for_write(&ws);
        blocked.record_note("unpublished", user.clone()).unwrap();
        assert_eq!(save_with_limit(&ws.root, &mut blocked, 1).unwrap_err().code, ErrorCode::OverLimit);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut retry = load_for_write(&ws);
        assert!(retry.record_note("unpublished", user.clone()).unwrap(), "a failed save is not a receipt");
        super::save(&ws.root, &mut retry).unwrap();
        assert!(!load_for_write(&ws).record_note("unpublished", user).unwrap());

        let future = br#"{"version":999,"items":{"future":"shape"}}"#;
        std::fs::write(&path, future).unwrap();
        assert_eq!(super::save(&ws.root, &mut first).unwrap_err().code, ErrorCode::NotSupported);
        assert_eq!(std::fs::read(&path).unwrap(), future, "a stale note writer never strips future metadata");
    }

    #[test]
    fn covered_notes_keep_their_request_relation_without_reviving_cleared_rows() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let note = UserItem::new("First part".into(), Vec::new());
        let mut initial = load_for_write(&ws);
        initial.record_note("request", UserItem::new("First part and second part".into(), Vec::new())).unwrap();
        super::save(&ws.root, &mut initial).unwrap();
        let mut before_coverage = load_for_write(&ws);

        assert!(initial.cover_note("note", note.clone(), "request").unwrap());
        assert!(!initial.cover_note("note", note.clone(), "request").unwrap());
        assert!(initial.cover_note("missing-parent", note.clone(), "unknown-request").is_err());
        assert!(initial.cover_note("request", note.clone(), "request").is_err());
        super::save(&ws.root, &mut initial).unwrap();
        let mut restored = load_for_write(&ws);
        assert_eq!(note_ids(&restored), ["request"], "covering a note never adds a second User row");
        assert!(restored.has_note("note", &note).unwrap(), "coverage is a display identity without a separate row");
        assert!(!restored.record_note("note", note.clone()).unwrap(), "a returned note retains its initial request's display identity");
        assert_eq!(restored.note_deliveries.iter().find(|saved| saved.id == "note").unwrap().covered_by.as_deref(), Some("request"));
        restored.record_note("another-request", UserItem::new("A later request".into(), Vec::new())).unwrap();
        assert!(!restored.cover_note("note", note.clone(), "another-request").unwrap());
        assert_eq!(
            restored.note_deliveries.iter().find(|saved| saved.id == "note").unwrap().covered_by.as_deref(),
            Some("request"),
            "an idempotent retry keeps its original association"
        );
        assert!(restored.cover_note("note", UserItem::new("Changed words".into(), Vec::new()), "request").is_err());
        super::save(&ws.root, &mut restored).unwrap();

        restored.clear();
        super::save(&ws.root, &mut restored).unwrap();
        assert!(before_coverage.record_note("note", note.clone()).unwrap(), "this writer has not seen the covering receipt");
        super::save(&ws.root, &mut before_coverage).unwrap();
        assert!(note_ids(&load(&ws)).is_empty(), "neither the cleared request nor a stale standalone note is resurrected");
        assert!(!load_for_write(&ws).record_note("note", note.clone()).unwrap());

        // The reverse race keeps an existing standalone row instead of treating a new
        // covering association's missing row as an explicit clear.
        let mut cover_first = load_for_write(&ws);
        let mut standalone = load_for_write(&ws);
        standalone.record_note("standalone", note.clone()).unwrap();
        super::save(&ws.root, &mut standalone).unwrap();
        cover_first.cover_note("standalone", note.clone(), "request").unwrap();
        super::save(&ws.root, &mut cover_first).unwrap();
        assert_eq!(note_ids(&load(&ws)), ["standalone"]);
        assert!(cover_first.note_deliveries.iter().find(|saved| saved.id == "standalone").unwrap().covered_by.is_none());
    }

    #[test]
    fn older_user_formats_still_read_without_inventing_delivery_identity() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "History", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        for original in [
            r#"[{"User":"Plain"},{"User":{"text":"Picture","pictures":["attachments/a.png"]}}]"#,
            r#"{"version":6,"items":[{"User":"Plain"},{"User":{"text":"Picture","pictures":["attachments/a.png"]}}]}"#,
        ] {
            std::fs::write(&path, original).unwrap();
            let mut feed = load_for_write(&ws);
            assert_eq!(feed.len(), 2);
            assert!(feed.note_deliveries.is_empty());
            assert!(note_ids(&feed).is_empty());
            assert!(matches!(&feed[0], FeedItem::User(UserItem::Text(text)) if text == "Plain"));
            assert!(matches!(&feed[1], FeedItem::User(user) if user.pictures() == [PathBuf::from("attachments/a.png")].as_slice()));
            super::save(&ws.root, &mut feed).unwrap();
            let round_trip = load_for_write(&ws);
            assert!(round_trip.note_deliveries.is_empty());
            assert_eq!(round_trip.items, feed.items);
        }
    }

    #[test]
    fn a_failed_new_retry_does_not_block_a_stale_runs_later_events() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Keep the conversation", TargetRef::None).unwrap();
        let inbox = Inbox::new(ws.inbox_dir());
        let id = inbox.post(RequestKind::Question, "Which colour?", "", Vec::new(), true, None).unwrap();
        let answer = |text: &str| crate::inbox::Answer { text: Some(text.into()), ..Default::default() };
        let stage_saved = |text: &str| {
            inbox.answer_with(&id, &answer(text), text, |request, submission, guard| {
                record_submission(&ws, request, text, submission, guard.unwrap())?;
                Err(ToolError::invalid("Publication was interrupted."))
            })
        };
        assert!(stage_saved("Blue").is_err());
        let mut live = load_for_write(&ws);
        assert!(stage_saved("Green").is_err());
        let saved_reply = load(&ws).into_iter().find(|item| matches!(item, FeedItem::Ask { request, .. } if request.id == id)).unwrap();
        assert!(matches!(&saved_reply, FeedItem::Ask { answer: Some(shown), .. } if shown == "Green"));
        assert!(inbox.answer_with(&id, &answer("Red"), "Red", |_, _, _| Err(ToolError::invalid("The new reply could not be saved."))).is_err());

        let event = FeedItem::Agent { text: "The run continued while the retry was pending.".into(), streaming: false };
        live.push(event.clone());
        super::save(&ws.root, &mut live).expect("a failed newer retry must not block later run events");
        for items in [&live.items, &load(&ws)] {
            assert!(items.contains(&saved_reply), "the already saved reply survives the stale writer");
            assert!(items.contains(&event), "unsaved run events are reconciled with the saved reply");
        }
        let mut displayed = live.items.clone();
        project_deliveries(&ws.root, &mut displayed);
        assert!(displayed.iter().any(|item| matches!(item, FeedItem::Ask { request, answer: None, .. } if request.id == id)));
        assert!(displayed.iter().any(|item| matches!(item, FeedItem::Error { message, .. } if message.contains("Green"))));

        inbox.answer_recorded(&ws, &id, &answer("Red"), "Red").unwrap();
        let saved = load(&ws);
        assert!(saved.contains(&event));
        assert!(saved.iter().any(|item| matches!(item, FeedItem::Ask { request, answer: Some(shown), .. } if request.id == id && shown == "Red")));
    }

    #[test]
    fn delivery_notices_translate_templates_without_changing_saved_words() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Keep the words", TargetRef::None).unwrap();
        let inbox = Inbox::new(ws.inbox_dir());
        let id = inbox.post(RequestKind::Question, "Question {reply}", "", Vec::new(), true, None).unwrap();
        let shown = "Reply {question}";
        let answer = crate::inbox::Answer { text: Some(shown.into()), ..Default::default() };
        assert!(
            inbox
                .answer_with(&id, &answer, shown, |request, submission, guard| {
                    record_submission(&ws, request, shown, submission, guard.unwrap())?;
                    Err(ToolError::invalid("Publication was interrupted."))
                })
                .is_err()
        );
        let saved = std::fs::read(ws.root.join(FEED_FILE)).unwrap();
        for unreadable in [false, true] {
            if unreadable {
                std::fs::write(ws.inbox_dir().join(format!("{id}.delivery.json")), b"malformed receipt").unwrap();
            }
            let translated = for_display_with(&ws, |notice| match notice {
                DeliveryNotice::Unconfirmed { question, reply } => {
                    craft_anything_platform::text::fill("Saved reply: {reply}; question: {question}", &[("reply", reply), ("question", question)])
                }
                DeliveryNotice::Retry => "Translated retry guidance".into(),
                DeliveryNotice::ReadFailed { reason } => format!("Translated failure: {reason}"),
            });
            let (message, guidance) = translated
                .iter()
                .find_map(|item| match item {
                    FeedItem::Error { message, remediation, .. } if message.starts_with("Saved reply:") => Some((message, remediation.as_deref().unwrap())),
                    _ => None,
                })
                .expect("the projected notice uses the client's wording");
            assert_eq!(message, "Saved reply: Reply {question}; question: Question {reply}", "inserted user text remains literal");
            assert!(if unreadable { guidance.starts_with("Translated failure:") } else { guidance == "Translated retry guidance" });
            assert_eq!(std::fs::read(ws.root.join(FEED_FILE)).unwrap(), saved, "translation never changes the saved reply or receipt identity");
            if unreadable {
                assert_eq!(std::fs::read(ws.inbox_dir().join(format!("{id}.delivery.json"))).unwrap(), b"malformed receipt");
            }
            assert!(translated.iter().any(|item| matches!(item, FeedItem::Ask { request, answer: None, .. } if request.id == id)));
        }
    }

    #[test]
    fn an_unusable_inbox_does_not_redirect_the_feed_lock_or_replace_history() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Keep my conversation", TargetRef::None).unwrap();
        let original = br#"{"version":5,"items":[{"User":"Keep this conversation"}]}"#;
        let path = ws.root.join(FEED_FILE);
        std::fs::write(&path, original).unwrap();
        let mut loaded = load_for_write(&ws);
        loaded.push(FeedItem::Paused);
        let before = loaded.items.clone();
        std::fs::remove_dir_all(ws.inbox_dir()).unwrap();
        std::fs::write(ws.inbox_dir(), b"An unexpected record").unwrap();
        assert!(super::save(&ws.root, &mut loaded).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(ws.inbox_dir()).unwrap(), b"An unexpected record");
        assert_eq!(loaded.items, before);

        #[cfg(unix)]
        {
            std::fs::remove_file(ws.inbox_dir()).unwrap();
            let outside = d.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, ws.inbox_dir()).unwrap();
            assert!(super::save(&ws.root, &mut loaded).is_err());
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "a linked inbox cannot receive our lock");
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(loaded.items, before);
        }
    }

    #[test]
    fn an_unreadable_feed_stays_read_only_after_it_is_repaired() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        std::fs::create_dir(&path).unwrap();
        let mut loaded = load_for_write(&ws);
        std::fs::remove_dir(&path).unwrap();
        let repaired = br#"{"version":5,"items":[{"User":"Keep this conversation"}]}"#;
        std::fs::write(&path, repaired).unwrap();
        loaded.push(FeedItem::Paused);
        assert!(super::save(&ws.root, &mut loaded).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), repaired);
    }

    #[test]
    fn damaged_bytes_are_kept_and_the_copy_is_reported_before_replacement() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        let original = b"{\"version\":5,\"items\":[\xff\x00";
        std::fs::write(&path, original).unwrap();
        let dir = ws.root.join(BACKUP_DIR);
        std::fs::create_dir(&dir).unwrap();
        let personal = dir.join("personal-notes.txt");
        std::fs::write(&personal, "Keep my notes").unwrap();
        let mut loaded = load_for_write(&ws);
        loaded.push(FeedItem::Paused);
        super::save(&ws.root, &mut loaded).unwrap();
        let backup = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).find(|p| p != &personal).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&personal).unwrap(), "Keep my notes");
        assert!(
            load(&ws).iter().any(|item| matches!(item, FeedItem::Error { remediation: Some(message), .. } if message.contains(&backup.display().to_string())))
        );
        super::save(&ws.root, &mut loaded).unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2, "ordinary saves do not make more backups");
    }

    #[test]
    fn a_failed_backup_does_not_replace_the_source_or_claim_success() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        let original = b"broken bytes";
        std::fs::write(&path, original).unwrap();
        let blocked = ws.root.join(BACKUP_DIR);
        std::fs::write(&blocked, "An existing personal file").unwrap();
        let mut loaded = load_for_write(&ws);
        let before = loaded.items.clone();
        assert!(super::save(&ws.root, &mut loaded).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(loaded.items, before);
        assert_eq!(std::fs::read_to_string(&blocked).unwrap(), "An existing personal file");
        std::fs::remove_file(blocked).unwrap();
        super::save(&ws.root, &mut loaded).unwrap();
        assert_ne!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn oversized_save_retries_leave_damaged_bytes_without_recovery_copies() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        let mut loaded = load_for_write(&ws);
        let original = b"broken conversation";
        std::fs::write(&path, original).unwrap();
        let before = loaded.items.clone();
        let without_path = serde_json::to_vec(&Saved { version: FEED_VERSION, items: before.clone(), note_deliveries: Vec::new() }).unwrap().len() as u64;
        let dir = ws.root.join(BACKUP_DIR);

        // The original items fit; adding the complete recovery path is what exceeds the limit.
        // Use a small limit to exercise the real save path without a 64 MiB fixture.
        for _ in 0..2 {
            assert_eq!(save_with_limit(&ws.root, &mut loaded, without_path).unwrap_err().code, ErrorCode::OverLimit);
            assert!(!dir.exists(), "a rejected save must not create a recovery folder or copy");
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(loaded.items, before);
        }

        std::fs::create_dir(&dir).unwrap();
        let personal = dir.join("personal-notes.txt");
        std::fs::write(&personal, "Keep my notes").unwrap();
        assert_eq!(save_with_limit(&ws.root, &mut loaded, without_path).unwrap_err().code, ErrorCode::OverLimit);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(&personal).unwrap(), "Keep my notes");

        super::save(&ws.root, &mut loaded).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "a later valid save keeps exactly one complete copy");
        let backup = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).find(|p| p != &personal).unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), original);
        assert_ne!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn a_damaged_feed_replaced_elsewhere_must_be_loaded_again() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        std::fs::write(&path, "damaged").unwrap();
        let mut loaded = load_for_write(&ws);
        let repaired = br#"[{"User":"Recovered elsewhere"}]"#;
        std::fs::write(&path, repaired).unwrap();
        assert_eq!(super::save(&ws.root, &mut loaded).unwrap_err().code, ErrorCode::FileChanged);
        assert_eq!(std::fs::read(path).unwrap(), repaired);
        assert!(!ws.root.join(BACKUP_DIR).exists());
    }

    #[test]
    fn oversized_and_newer_feeds_cannot_be_replaced_by_fallback_history() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Fallback", TargetRef::None).unwrap();
        let path = ws.root.join(FEED_FILE);
        std::fs::File::create(&path).unwrap().set_len(MAX_FEED_BYTES + 1).unwrap();
        let mut loaded = load_for_write(&ws);
        assert_eq!(super::save(&ws.root, &mut loaded).unwrap_err().code, ErrorCode::OverLimit);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), MAX_FEED_BYTES + 1);
        let future = br#"{"version":999,"items":{"future":"shape"}}"#;
        std::fs::write(&path, future).unwrap();
        let mut loaded = load_for_write(&ws);
        assert_eq!(super::save(&ws.root, &mut loaded).unwrap_err().code, ErrorCode::NotSupported);
        assert_eq!(std::fs::read(path).unwrap(), future);
        assert!(!ws.root.join(BACKUP_DIR).exists());
    }

    #[test]
    fn file_formats_doc_lists_current_manifest_and_feed_versions() {
        let doc = include_str!("../../../docs/file-formats.md");
        let manifest = format!("`MANIFEST_VERSION` = {} ", crate::workspace::MANIFEST_VERSION);
        let feed = format!("`FEED_VERSION` = {} ", FEED_VERSION);
        assert!(doc.contains(&manifest), "docs/file-formats.md must list {manifest}");
        assert!(doc.contains(&feed), "docs/file-formats.md must list {feed}");
    }

    #[test]
    fn history_rebuilds_from_the_manifest() {
        let d = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(d.path(), "x", "Clone it", TargetRef::None).unwrap();
        ws.manifest.checks.push(CheckResult { similarity: Some(70.0), ..CheckResult::new(CheckResult::WEB_VISUAL, 1, true, "") });
        ws.manifest.last_reply = "Built a page.".into();
        ws.save().unwrap();
        Inbox::new(ws.inbox_dir()).post(RequestKind::Question, "Blue or red?", "", vec![], true, None).unwrap();
        let f = history(&ws);
        assert!(matches!(&f[0], FeedItem::User(r) if r.text() == "Clone it"));
        assert!(matches!(f.last(), Some(FeedItem::Ask { answer: None, .. })), "pending questions come back");
        assert_eq!(f.len(), 4);
    }

    #[test]
    fn a_prompt_keeps_its_pictures_with_it() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Clone it", TargetRef::None).unwrap();
        let pictures = vec![ws.root.join("attachments/picture-1.png"), ws.root.join("attachments/picture-2.webp")];
        save(&ws.root, &[FeedItem::User(UserItem::new("Make it blue".into(), pictures.clone()))]).unwrap();
        let loaded = load(&ws);
        assert!(matches!(&loaded[0], FeedItem::User(u) if u.text() == "Make it blue" && u.pictures() == pictures.as_slice()));
        // A prompt with no pictures is still saved as the plain string older feeds hold.
        save(&ws.root, &[FeedItem::User(UserItem::new("Add tags".into(), Vec::new()))]).unwrap();
        let raw: Value = serde_json::from_slice(&std::fs::read(ws.root.join(FEED_FILE)).unwrap()).unwrap();
        assert_eq!(raw["items"][0]["User"], "Add tags");
        assert!(raw["items"][0]["User"].is_string());
    }

    /// #504: a plan card can be folded, the steps stay in the conversation, and a folded plan stays
    /// folded after a restart. A file from before folding (version 3) still shows its plan.
    #[test]
    fn a_folded_plan_stays_folded_and_its_steps_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "A game", TargetRef::None).unwrap();
        let steps = vec![PlanStep { text: "Lay out the arena".into(), doing: "Laying out the arena".into(), status: PlanStatus::Doing }];
        save(&ws.root, &[FeedItem::User(UserItem::Text("A game".into())), FeedItem::Plan(steps.clone())]).unwrap();
        assert!(visible_plan(&load(&ws)).is_some(), "the plan shows before it's folded");
        assert!(dismiss_plan_saved(&ws).unwrap(), "the plan folds");
        let folded = load(&ws);
        assert!(visible_plan(&folded).is_none(), "folded after a restart too");
        assert!(folded.iter().any(|i| matches!(i, FeedItem::Plan(p) if p == &steps)), "the steps are kept");
        assert!(!dismiss_plan_saved(&ws).unwrap(), "folding again changes nothing");
        save(&ws.root, &[FeedItem::User(UserItem::Text("Hi".into()))]).unwrap();
        assert!(!dismiss_plan_saved(&ws).unwrap(), "a conversation with no plan has nothing to fold");
        std::fs::write(ws.root.join(FEED_FILE), br#"{"version":3,"items":[{"Plan":[{"text":"Lay out","doing":"Laying out","status":"Doing"}]}]}"#).unwrap();
        assert!(visible_plan(&load(&ws)).is_some(), "a version 3 plan still shows");
    }

    /// #504: a step marked stopped when a run ended stays in the saved conversation (it's part of
    /// the plan card's data, not a display flourish).
    #[test]
    fn a_stopped_step_is_kept_across_saves() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "A game", TargetRef::None).unwrap();
        let steps = vec![
            PlanStep { text: "Lay out the arena".into(), doing: "Laying out the arena".into(), status: PlanStatus::Done },
            PlanStep { text: "Add the snake".into(), doing: "Adding the snake".into(), status: PlanStatus::Stopped },
            PlanStep { text: "Keep score".into(), doing: "Keeping score".into(), status: PlanStatus::Todo },
        ];
        save(&ws.root, &[FeedItem::User(UserItem::Text("A game".into())), FeedItem::Plan(steps)]).unwrap();
        let loaded = load(&ws);
        assert!(matches!(visible_plan(&loaded), Some(p) if p.iter().any(|s| s.status == PlanStatus::Stopped)));
    }

    #[test]
    fn older_files_load_answers_are_kept_and_newer_files_are_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let ws = Workspace::create(d.path(), "x", "Clone it", TargetRef::None).unwrap();
        save(&ws.root, &[FeedItem::User(UserItem::Text("Clone it".into())), FeedItem::Agent { text: "Done.".into(), streaming: true }]).unwrap();
        assert!(matches!(load(&ws).as_slice(), [FeedItem::User(_), FeedItem::Agent { streaming: false, .. }]), "nothing streams after a restart");
        let raw: Value = serde_json::from_slice(&std::fs::read(ws.root.join(FEED_FILE)).unwrap()).unwrap();
        assert_eq!(raw["version"], FEED_VERSION);
        // A feed saved before versioning (the bare list) still loads.
        std::fs::write(ws.root.join(FEED_FILE), br#"[{"User":"Old request"}]"#).unwrap();
        assert!(matches!(load(&ws).as_slice(), [FeedItem::User(r)] if r.text() == "Old request"));
        // Answers given with no run going are saved too.
        let inbox = Inbox::new(ws.inbox_dir());
        let id = inbox.post(RequestKind::Question, "Blue or red?", "", vec![], true, None).unwrap();
        let question = inbox.pending().into_iter().find(|r| r.id == id).unwrap();
        inbox.answer(&id, &crate::inbox::Answer { choice: Some("Blue".into()), ..Default::default() }).unwrap();
        record_answer(&ws, &question, "Blue").unwrap();
        assert!(std::fs::read_to_string(ws.root.join(FEED_FILE)).unwrap().contains("\"Blue\""));
        // #176: one the saved conversation never had (posted from outside a run, answered before
        // anything saved it) is kept with its answer, once, and still after the inbox forgets it.
        save(&ws.root, &[FeedItem::User(UserItem::Text("Clone it".into()))]).unwrap();
        let id = inbox.post(RequestKind::Question, "Which scope?", "", vec![], true, None).unwrap();
        let question = inbox.pending().into_iter().find(|r| r.id == id).unwrap();
        inbox.answer(&id, &crate::inbox::Answer { choice: Some("Minimal".into()), ..Default::default() }).unwrap();
        let _ = std::fs::remove_file(inbox.dir().join(format!("{id}.request.json")));
        let _ = std::fs::remove_file(inbox.dir().join(format!("{id}.answer.json")));
        record_answer(&ws, &question, "Minimal").unwrap();
        let asks =
            |f: &[FeedItem]| f.iter().filter(|i| matches!(i, FeedItem::Ask { request, answer: Some(a), .. } if request.id == id && a == "Minimal")).count();
        assert_eq!(asks(&load(&ws)), 1, "kept with its answer");
        record_answer(&ws, &question, "Minimal").unwrap();
        assert_eq!(asks(&load(&ws)), 1, "not twice");
        // One from a newer Craft Anything is shown as far as we can, never written over.
        let newer = br#"{"version":99,"items":[{"User":"From the future"}],"extra":1}"#;
        std::fs::write(ws.root.join(FEED_FILE), newer).unwrap();
        assert!(save(&ws.root, &[FeedItem::User(UserItem::Text("x".into()))]).is_err());
        assert_eq!(std::fs::read(ws.root.join(FEED_FILE)).unwrap(), newer);
    }
}
