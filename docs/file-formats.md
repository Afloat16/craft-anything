# File formats

The table below lists the files that carry a Craft Anything format version and how older and newer
versions are handled. When a file has migration steps, Craft Anything parses it into raw JSON or
TOML, runs the steps up to the current version, then decodes it into Rust types. The step runner
is `crates/engine/src/versioned.rs`.

| File | Owner | Current version | Older files | Newer files |
|---|---|---|---|---|
| `<project>/craft.json` | `engine::workspace` (`Manifest`) | `MANIFEST_VERSION` = 8 (`version`; missing = 0; 3 adds `approvals`, 4 adds the saved builder session's mode `agent_session_deep`, 5 adds the current capture's mode `capture_deep`, 6 adds the toolchain a move to another language was confirmed with, `toolchain`, 7 adds the optional website-language choice `website_language`, 8 adds an optional immutable project `generation` without changing version-7 fields; a version-3 session and a version-4 capture migrate as Deep) | brought forward, saved as current | opened read-only: saving is refused, also by a build that read the file before a newer one brought it forward (builds before version 6 don't check this, so close them before running a newer one on the same project) |
| `<project>/inbox/project-lifecycle.json` | `engine::workspace::lifecycle` (under the permanent `inbox/project.lock`) | `kind = "craft-anything-project-lifecycle"`, `version = 1`; generation, original creation time, `app_in_root` and `preparing`/`active`/`terminal` state | only a legacy manifest without a generation can initialize a missing record on its first mutation; reads do not create it | unknown, malformed, linked or non-regular records are preserved and writes are refused |
| `<project>/inbox/build-progress.json` | `engine::workspace::progress` (`BuildProgress`; written only by the rebuild run) | `BUILD_PROGRESS_VERSION` = 2 (`version`; missing = 0; 2 adds `checked`, the round kept while nothing it looked at changes) | brought forward; an absent file starts with no counted turns | the build stops and the record is left unchanged |
| `<project>/inbox/queued-request.json` | `ai::rebuild::queued_request` (`QueuedRequest`; written before a run joins the queue) | 3 (`version`, required; `message` and original request time `asked`, optional `shown`, `shown_pictures` and `carried_notes` defaulting to empty lists; carried notes record their id and original text, shown text, pictures and known time; schema derived from the record type) | version 1 has no carried-note identities, so separately waiting notes are preserved; versions 1 and 2 have no request time and migrate with the Unix epoch; an absent file means no queued request | the start stops and the record is left unchanged |
| `config.toml` (`settings::config_dir()`) | `engine::settings` (`Settings`) | `SETTINGS_VERSION` = 2 (`version`; missing = 0; 2 moved `[engines.ghidra] enabled` to `deep_mode`) | brought forward | loaded, never saved over |
| `<name>.cany/project.toml` | `engine::project` (`ProjectMeta`) | `FORMAT_VERSION` = 1 (`format_version`, required) | brought forward | refused, with "update Craft Anything" |
| `<project>/transcript.json` | `ai::context` (the API builder's conversation) | `TRANSCRIPT_VERSION` = 2 (`{version, deep, history}`; a version-1 transcript counts as Deep) | read as before; one without `deep` is resumed only in Deep | skipped when resuming (see [Newer files](#newer-files)) |
| `<project>/app/mechanics.json` | `engine::mechanics` (written by the builder, read by `MechanicsCheck`) | `MECHANICS_VERSION` = 1 (`version`; missing = 1) | — | the check fails and says so |
| `<project>/checks/round-N/self-test.json` | `engine::self_test` (written by the built game's `--self-test`, read by `SelfTestCheck`) | 1 (`version`; missing = 1) | — | the check fails and says so |
| `<project>/usage.json` | `engine::workspace` (`ProjectUsage`; written by builds and questions) | `USAGE_VERSION` = 2 (`version`; missing = 0; 2 adds `restarted`, so a build that reads up to 1 refuses a restarted record instead of saving it without the mark) | brought forward, saved as current; a version-1 record without `restarted` migrates as `false`, one that has it keeps it; absent `tokens_incomplete` means no missing token counts were recorded | read as far as its fields are known, never written over |
| `<project>/questions.json` | `engine::questions` (`AskedQuestion`, written by `rebuild_question_ask`) | `QUESTIONS_VERSION` = 1 (`{version, items}`) | read as before | read as far as its fields are known |
| `<project>/pinned/<n>/pin.json` | `engine::pins` (`Pin`) | `PIN_VERSION` = 3 (`version`; missing = 1, any other value that is not a whole number is refused; 2 records the selected program for a copied direct launch; 3 marks a website's pin, `site`) | brought forward | read as far as its fields are known, never written over (renaming is refused) |
| `<folder>/standin.json` | `engine::tools::standin_tools` (`analysis::standin::StandIn`; written only by `web_standin_build`) | `STANDIN_VERSION` = 2 (`version`, required; 2 adds each sample's place in the recording, `order`, and `write` for an answer to a write; a version-1 file has neither: its answers replay in turn, and a write gets each one once) | brought forward | refused, with "update Craft Anything", and never written over |
| `<folder>/craft-pseudocode-export.json` | `engine::tools::program_facts_tools` (`ExportState`; written by `native_source_folder_write`) | `EXPORT_STATE_VERSION` = 2 (`version`, required; 2 records the source of each function) | version 1 records migrate as built-in code, preserving completed files | refused and never written over |
| `<project>/feed.json` | `engine::feed` (written by the run and answer clients) | `FEED_VERSION` = 7 (`{version, items, note_deliveries}`; a bare list = 0; 4 adds `PlanDismissed`; 5 stops open steps at a run's end; 6 adds optional `Ask.submission`; 7 binds displayed note rows to retained identities) | older answers retain their legacy meaning with no submission identity; older User rows have no note identity; saved as current | never written over; the conversation is rebuilt from the project for display |
| `<project>/inbox/notes/<id>*.json` | `ai::rebuild::notes` | 1 (`version, id, text, left, questions, prompt, returned`; questions default to empty and both flags to false) | a missing version is legacy 0; original text, pictures and request time are retained | unknown versions and ambiguous acceptance states are preserved and the next start is refused |
| `<project>/inbox/<id>.delivery.json` | `engine::inbox::delivery` (written while holding the request's sidecar OS lock) | `format = "craft-anything-inbox-delivery"`, `version = 1`; request id, submission hash, answer hash and `staged`/`delivered` state | absent means no receipt, not proof of delivery | unsupported, malformed, linked, non-regular and oversized records are preserved and the submission is refused |

A saved `User` message with pictures is `{text, pictures: [paths]}`, where the pictures are the
copies in the project's `attachments/`; an ordinary message without pictures stays the plain
string earlier versions wrote. An identified note uses `{text, pictures, delivery}`, including an
empty picture list when appropriate. The single object form preserves the optional delivery
identity when reading either old or new rows. Display comparisons still use words and pictures;
identity comparisons use `delivery` separately.

Version 7 writes a note's identified User row and its `note_deliveries` entry together in the
same atomic feed replacement. Entries are an ordered list of `{id, user, covered_by?}`, with the
original visible content in `user`. An optional `covered_by` points directly to an existing initial
request's receipt: that note was included in the request's User row and has no separate row.
The initial row and its covering receipts are saved together, including before submission.
These receipts record display identity, not adapter acceptance: the separate note state controls
whether its prompt can be replayed. A local refusal therefore keeps the note recoverable without
showing its words twice. A covering request may have been cleared, without making its notes
appear as separate rows. The first persisted association is retained on an exact retry.
Retrying the same id and content does not append another row; using
the id for different words or pictures is refused. Equal content with different ids, or an
ordinary User message with the same content, remains separate.

Clearing a note row retains its receipt as a tombstone. Recovery does not resurrect that row,
and neither a writer that retained the old row nor one that predates the delivery can bring it
back. Under the existing feed lock, saves merge delivery identities and actual identified rows
from the latest saved file, keeping persisted note order before newly added notes. They do not
reconstruct a row from a tombstone's text. Receipt and row conflicts are preserved and reported.
This extends the existing lifecycle reservation and atomic save path; a failed write or sync
is not a successful persistence result.

Other JSON in a project (`assets.json`, `inbox/` except `notes/`, `build-progress.json`, `project-lifecycle.json` and `*.delivery.json`, `checks/`,
evidence records) has no version yet; add one the first time its shape changes.

The queued request keeps the person's words, attachment paths and original request time, not a
builder choice, mode, run budget or queue position. The next manual start restores it when no
new message was supplied. Version 3 requires the original `asked` time, including its subsecond
precision. Versions 1 and 2 lacked it and conservatively use the Unix epoch, so restarting cannot
make an old request clear a later timestamped Ghidra stop. A new explicit message keeps its own
request time.

Version 3 optionally keeps `carried_display: {request, asked}`: the separate visible request
before waiting notes were prepended, and that request's original time. `request` is a UserItem
or null when the message consists only of carried notes. This metadata lets a retry display
only previously unseen note identities and a genuinely new request while retaining every
carried note in the builder's prompt. Missing metadata stays unknown; the reader does not infer
request boundaries from matching text. It is display metadata, not evidence of adapter acceptance.

The file is capped at 16 MiB; malformed, oversized, unreadable and newer records are
never treated as an absent request or overwritten. Reading does not consume it. Starting a
worker removes the matching saved record; a failed start or a pause leaves it for retry. This
backup does not provide exactly-once delivery across a crash after the worker has started.

## Stand-in cached responses

Version 1 stand-in files retain a recorded 304 when no usable cached body was saved. Those samples
remain in the file for diagnostics, but replay skips them within the best matching path, query and
operation group. If that group has no usable answer, it reports `cached_body_unavailable` instead
of sending a bare 304 to a fresh client. A usable cached body is still stored and replayed as a 200
with `was_not_modified: true`. This interpretation also applies to existing v1 files; the persisted
shape and version are unchanged.

## Resumable pseudo-C exports

Version 2 records each function's `source`: its decompiler (`engine`), the returned function's
`entry` in the built-in address space, and `engine_entry` when Ghidra loaded the program elsewhere.
The engine version and selected language are kept when known. The map key and file name use the
requested entry, so a returned containing function cannot change the resume key. `structured` is
null when the decompiler does not report that property.

Version 1 used only the built-in lifter. Its migration records that source for each function and
keeps its `structured` flag. Existing code files are left alone: later runs can finish the same
folder with Ghidra, with each old and new file still attributed to the engine that wrote it.
The state records what was written; completion and source counts check which files still exist.
A missing file counts as unfinished even when a call's writing budget is zero.

The state must be a regular file of at most 256 MiB. Broken, unrecognised and newer states are
refused before files are written. The generated schema is
[`pseudocode-export.schema.json`](schemas/pseudocode-export.schema.json).

## Rebuild note delivery

An unclaimed note is `<id>.json`; a locally prepared prompt is `<id>.prompt.json`. Both retain
the original words, pictures and request time for a later run. A send first moves its prepared
notes to `<id>.sending.json` under the captured project's lifecycle reservation. Only a local
adapter refusal permits them to return to the prepared state. Sending and retrying without
notes use the same project identity guard.

Local acceptance moves the record to `<id>.read.json` with `prompt = true`. Until the turn's
outcome is known, a remaining sending record or accepted prompt is ambiguous on restart:
the run stops and preserves it for inspection instead of automatically replaying it. A
confirmed completed prompt can be retired. A request returned after an unreceived or lost
turn retains its original identity and time with `returned = true`; preparing it again
rechecks which answers the current mode may receive.

A hook claims the pending name as `<id>.read.json` with `prompt = false`. Its saved questions
are the exact answers attached to that delivery. Recovery acknowledges this delivery without
sending its text again. Before completing acknowledgement, it ensures the identified note
row is saved in the feed; the same delivery id makes this retry harmless, including when an
earlier feed write succeeded but subsequent bookkeeping failed. Settings and answer updates
must also succeed before the delivery record is retired.

## Damaged project conversations

`feed.json` reads accept regular files up to 64 MiB. Missing files use the project's manifest
history. An unreadable, oversized or newer file stays untouched: the writer keeps that failed
read and cannot save fallback history over it, even if the file becomes readable during a run.
Reopening the project starts a new read.

Readable bytes that are not a supported feed use the manifest history with a notice. Before
replacing them, a save creates a new file in the project's `feed-recovery/` folder, writes the
exact original bytes and syncs the copy (and, on Unix, its parent folders). It neither replaces
nor deletes existing recovery files. The saved notice names the complete copy; a failed copy
leaves `feed.json` unchanged and reports the failure. If those damaged bytes changed since the
writer loaded them, saving asks the person to reopen instead. Ordinary later saves do not make
new copies. Damaged-byte preservation itself does not change the item shape; version 6 adds the
separate reply-delivery identity described below.

## Inbox reply delivery

A recorded reply opens its existing `<id>.request.json` and reserves `<id>.request.lock` with
an OS file lock, writes a `staged` receipt, saves the shown words and submission identity in
`feed.json`, then publishes `<id>.answer.json`. A failed save returns before publication. A
failure that leaves no published answer keeps the saved words and pending question; a later
changed reply can replace that pending submission. If the answer write succeeds but the
following inbox sync fails, the answer is already visible: an exact retry retries the sync,
and a changed reply is refused.
The identity is SHA-256 of the JSON tuple `(request id, complete Answer, shown words)`, and a
separate SHA-256 binds the canonical serialized `Answer`. Equal shown words with different
approval choices therefore remain different submissions. Receipt reads are capped at 4 KiB;
request writes and bounded reads are capped at 1 MiB. Answer reads and
serialization are capped at 64 MiB; oversized answers fail before staging or persistence.
Submission hashes stream the canonical JSON without allocating another copy of a reply.
An observer that does not hold the reservation pairs an answer only with a receipt identity
that agrees before and after its read. A changing identity is retried a bounded number of
times, so a changed retry cannot borrow an older staged submission's identity.

The waiter takes the same sidecar lock before either consuming an answer or withdrawing the
question. An accepted save finishes before cancellation: a published answer wins, while a
failed save lets cancellation withdraw the request. Answer/receipt identity mismatches,
invalid receipt content or file shape, unsupported receipt versions and size-limit failures
end the wait immediately. Potentially transient file-access failures (`FileError` or `NoPermission`,
including Windows sharing violations) get a separate two-second consecutive retry budget,
bounded also by cancellation and the ask deadline. A healthy pending read clears that short
budget, not the ask deadline. When an unreadable wait ends, the request is withdrawn before
the error returns; its answer and receipt bytes are preserved for recovery. A failed
withdrawal is reported as such, with no claim that the request ended.

The receipt's `delivered` state is retained proof of publication, not acknowledgement that an
agent received the answer. A readable matching answer already supplies that proof while its
receipt is still `staged`. Before handing the answer to its caller, the waiter confirms and
syncs the receipt, then removes or tombstones the request. Potentially transient finalization
access failures get a separate two-second budget inside that same active wait, bounded also
by cancellation and the ask deadline. Between attempts the waiter releases the reservation
and re-reads the answer and receipt; a successful read does not reset this finalization budget.
The question and approval tools do not need to issue a second wait for a transient failure.
A permanent failure, or an exhausted finalization budget, returns an error without handing
out an answer. Publication evidence is retained, and the error identifies the original inbox
ID. If the request remains live, an inbox caller can retry that same ID after access is
restored; asking the question or approval tool again creates a new request and does not
resume this saved answer. Changed replies remain refused. The request is not retired ahead
of confirmation, because a failed
confirmation would otherwise leave no live request for that recovery. If withdrawal reports
an error after making the request absent or empty (for example, a tombstone sync failure),
the waiter checks that terminal state again while holding its reservation, logs the failure,
and returns the answer once; a later wait cannot recover it from the ended request.
This guarantees the runtime handoff; it does not establish crash-atomic acknowledgement or
durability for a failed sync.
A successful wait removes or tombstones its request before returning the answer, so later waits
cannot hand out that answer again even if answer-file cleanup fails. On Unix, receipt
publication and saved-feed replacement sync their parent directories. A retry of the exact
published submission succeeds without repeating persistence, including after consumption.
A different payload is refused once published.

The request data stays readable while the separate coordination file is locked, including
on Windows. Listing requests never acquires that lock, so persistence can call back into
feed loading without waiting on its own reservation. Older pending requests acquire a
sidecar on first use. Every holder rechecks the immutable request after acquiring the lock.
Terminal cleanup removes or tombstones the request before removing its sidecar; request IDs
are never reused, so neither a previously opened handle nor a recreated sidecar can revive
an ended question. A failed cleanup may leave an unused sidecar, which the owned inbox keeps.

Confirmed receipts are deliberately retained as delivery tombstones after consumption: their
identity and answer hash distinguish an exact retry from a changed reply after both request
and answer files are gone. Expiring them on a timer would break that retry guarantee. Each
receipt is capped at 4 KiB and contains no copy of the reply text. They remain with this
project's history and are removed with its owned inbox when the project is deleted; there is
no age-based background cleanup. Unknown or malformed receipt files are left unchanged.
Staged receipts referenced by saved feed rows are retained too: their current submission
identity lets a stale writer distinguish its older reply from a later saved, unpublished
reply. Removing that evidence on withdrawal would break the merge decision and could leave
the newer words unprotected. Both states follow the owned inbox's project lifetime.

Display readers project a clone of saved or live writer data on a worker. A receipt-bound row
is shown answered only when its identity matches the readable answer or confirmed receipt.
Otherwise its words remain visible with pending-delivery guidance and a still-waiting question
remains answerable. Version 5 and earlier rows have no identity and keep their legacy meaning.
Only an absent request entry or an empty withdrawal tombstone proves that a question ended;
an unreadable request is not treated as withdrawal. Before projecting a terminal request as
withdrawn, the reader rechecks its delivery receipt to preserve concurrent confirmation.
Projection notices are translated by the UI before literal question and reply values are
inserted; CLI and MCP keep their English wording. They are not written back into the conversation. UI reply writes also run on a
worker; a failed submission keeps the typed draft.

Every feed save holds the permanent owner-only regular `<project>/inbox/feed.lock`, rereads the
latest feed, and keeps receipt-bound replies saved by other request writers. Lock ordering is
project lifecycle reservation, request, then feed; saving never takes a request lock. A live
reply takes its in-memory feed mutex before those locks. Compound operations pass their
existing reservation into feed reads and saves rather than acquiring it again. Competing
submitters or feed writers report a busy error after two seconds. A linked or non-directory
inbox is refused. Saving does not remove the lock file. Copies exclude the inbox, and deletion
removes its payload while retaining the project reservation described below. A root-level
`feed.lock` remains the person's app content, including during copying and deletion.

## Project creation, copying and deletion

New projects have a random 128-bit hexadecimal `generation` in version-8 `craft.json`. A copy
gets its own generation and publishes its manifest only after copying app, reference and
capture payloads. Activation of the separate reservation record follows the manifest write.
An interrupted copy without a manifest remains an unpublished `preparing` reservation; a
later creator refuses to take over those partial files. If publication stops after writing
the manifest but before activation, the project remains readable and can be deleted, but
normal writes are refused.

The OS lock is the permanent regular `inbox/project.lock`; the lifecycle JSON is a separate
file so Windows readers never reopen locked data to read its contents. Creation, copying,
manifest mutations and deletion hold the lock exclusively. Short feed, inbox, note, activity,
transcript and attachment operations hold it shared. Normal acquisition is bounded by two
seconds. An active question waiter retries this temporary contention while checking its
cancellation and actual question deadline. A short copy-lock timeout does not end the wait.
If cancellation or the question deadline prevents acquiring the reservation to withdraw the
question, it returns an explicit error without handing out an answer or changing the request.
An already accepted answer holds a shared reservation, so the waiter can still reach its
request lock and let that acceptance finish before withdrawing.

An operation on a nested project first reserves existing project ancestors shared, in
root-to-leaf order. Before changing its terminal record or payloads, a deletion also reserves
existing descendant projects in the paths it will remove. This covers a child operation that
started before an ancestor became a project. A blocked descendant leaves the parent's
record and payloads unchanged. The checks do not reserve a future descendant that has not
yet published a project manifest or coordination metadata, or an external process's namespace
changes. An unrelated `inbox/project.lock` alone does not make an app directory a project;
recognized project metadata or a lifecycle record is required.

Discovering a legacy descendant without coordination files does not create an inbox, lock
file or active record. The scan locks its existing `craft.json` exclusively; a first legacy
writer holds that manifest shared until it has acquired the permanent project lock. If the
scan finds that the writer has established the permanent lock, it releases the manifest
before waiting on that lock, so the writer can continue reading its manifest on Windows.

Deletion then marks the original generation terminal, cleans owned payloads, and
removes `craft.json` after successful cleanup. A cleanup error keeps the manifest readable;
only deletion of that same incarnation may continue. Successful deletion deliberately leaves
the small `inbox/project.lock` and `inbox/project-lifecycle.json` shell. Recreating in that
folder reuses the same lock inode only after validating a terminal record, absence of the
old manifest and owned payloads, and no extra inbox entries. Unknown inboxes and unfinished
creations are not empty destinations. Personal app files, including an existing root
`feed.lock`, are preserved; reusing a folder containing them still requires choosing Edit
or Start from. Ancestor coordination reuses each existing project's inbox lock, with the
existing manifest coordinating the first legacy reservation. No additional directory-wide
or per-user global lock file is created.

A Workspace retains its original directory handle as well as its generation. Loaded feeds,
inboxes, activity writers, usage clocks, queued notes and API conversations carry that
original identity; saving does not reopen the path to claim whichever project is there now.
An attached investigation's evidence, unknowns and annotations use its captured project
owner through the whole write. An unrelated inbox's identity error does not prevent a
standalone investigation from saving, including another `.cany` store inside the same
workspace. Implicit inbox ownership covers only its `investigation.cany` store and aliases;
callers can still explicitly bind an investigation to its captured owner.
Local MCP commands and notes hooks also carry the expected generation, so a command prepared
by an old run cannot attach to a cooperating replacement created before the command starts.
Legacy manifests keep `generation = None` on ordinary saves. Their held directory identity
and original creation time remain bound; a new creation always has a new generation.
Read/display paths validate the same identity before and after reading and create no
reservation metadata, including in a legacy folder that can only be read.

This coordinates processes implementing this protocol on filesystems that support these OS
locks. A process without access to the shared reservation fails rather than choosing another
lock. It does not make arbitrary external renames or file edits atomic, stop an older Craft
binary or an external builder from writing, or provide a crash-atomic filesystem transaction.
Target-tool I/O, whole-build ownership and attaching to another process's
running build remain separate concerns; the latter are tracked in
[PR #1972](https://github.com/storytold/craft-anything/pull/1972).

### Saved UI drafts

UI preferences retain the existing `unsent` map from project path to text. The optional
`unsent_identities` map records each draft's original canonical project root and nonempty
generation. After restart, only a matching generation may restore the text into an empty
prompt. Opening a replacement does not relabel an older saved draft with the new generation.
Drafts from older preferences, and legacy projects without a generation, keep their saved
text but are not restored automatically across a restart because their identity cannot be
proved. Same-session legacy drafts continue to use their retained live identity.

### Pending notes during a run

A prepared follow-up prompt retains its note batch until the adapter accepts its submission.
Preparation, progress-save, preflight errors and local submission refusals restore that batch
ahead of later arrivals. Two confirmed empty builder attempts return their unreceived notes;
an empty attempt followed by a locally refused retry also returns them. An accepted retry
does not duplicate their delivery event.
An existing regular `*.read.json` marker with `prompt = false` means the hook already claimed
the note; delayed bookkeeping does not put it back into the unsent queue or a finished run's
next message. Accepted prompts use the same suffix with `prompt = true`, as described above.
The final no-prompt check still acknowledges claimed notes, including request settings and
Just-ask answers, before removing their markers. Busy acknowledgements remain separate from
unsent requests and can retry without repeating the prompt.
An explicitly lost conversation may return its claimed notes through the existing recovery
path. If the original project or its read markers cannot be verified at finished-run handoff,
the queue stays in that run's memory and the error is logged. This is not durable recovery
for memory-only notes after process exit.

## Newer files

Craft Anything does not migrate newer files backward when reading them. What happens when saving
depends on the format. `craft.json` and `config.toml` are still read as far as their fields are known,
so the person can see their project or keep their settings; every save returns a `ToolError` that
says to update Craft Anything. A newer `craft.json` whose fields can't be read at all is refused the
same way, and a newer `config.toml` that can't be read gives defaults without touching the file.
A newer `.cany` is refused outright: its evidence layout may have changed in ways we can't
see.

The API builder skips newer transcripts when resuming and leaves the file in place. If a fresh
build later saves a transcript to the same path, it replaces the existing file.

A file that can't be parsed is not "newer": `config.toml` is set aside as `config.toml.broken` and
defaults are used; an unreadable `craft.json` gives a plain-English error when opened and is left
out of the project list.

## Adding a migration step

1. Bump the version constant (`MANIFEST_VERSION`, `SETTINGS_VERSION` or `FORMAT_VERSION`).
2. Append one function to the matching steps list (`MANIFEST_STEPS`, `SETTINGS_STEPS`,
   `FORMAT_STEPS`). It takes the raw document from version n to n + 1: rename, move or fill keys.
   Return `Err` with a plain-English reason when it can't. A compile-time assertion fails if the
   list and the constant disagree.
3. Add a test that reads a literal sample of the old file (keep the existing samples; old files
   must keep loading forever).
4. For `craft.json`, `inbox/build-progress.json`, `mechanics.json`, `self-test.json` and `craft-pseudocode-export.json`, run `cargo xtask schemas` and commit `docs/schemas/`.
   `cargo xtask schemas --check` (and an engine test) fail when the published schema is stale.
