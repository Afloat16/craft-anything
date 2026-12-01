use super::*;

#[test]
fn carried_notes_survive_preflight_and_refusal_until_the_initial_prompt_is_accepted() {
    use craft_anything_engine::workspace::progress::BUILD_PROGRESS_FILE;

    struct Initial {
        refuse: bool,
        sent: usize,
    }
    impl Conversation for Initial {
        fn send(&mut self, text: &str) {
            let _ = self.try_send(text);
        }
        fn try_send(&mut self, text: &str) -> Result<(), ToolError> {
            assert_eq!(text, "Keep the original carried request");
            self.sent += 1;
            if self.refuse { Err(ToolError::invalid("Locally refused before acceptance.")) } else { Ok(()) }
        }
        fn last_turn_empty(&self) -> bool {
            true
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            assert!(!self.refuse, "refused requests cannot be polled");
            vec![AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            }]
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }

    for durable in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(directory.path(), "Initial handoff", "Build it", TargetRef::None).unwrap();
        let note = Note {
            id: 701,
            text: "Keep the original carried request".into(),
            shown: "Original carried request".into(),
            pictures: vec![PathBuf::from("pictures/original.png")],
            questions: Vec::new(),
            added: std::time::UNIX_EPOCH + Duration::from_secs(17),
        };
        let carried = notes::Carried::from(&note);
        let dir = notes::notes_dir(&ws.inbox_dir());
        if durable {
            notes::hand_over(&dir, note.id, &note.text, Some(&carried.note)).unwrap();
        }
        let mut run = bare_run(&ws);
        run.initial_note_ids.insert(note.id);
        let recovered = recover_notes(&ws, &run.inbox, false, std::slice::from_ref(&carried)).unwrap();
        assert_eq!(recovered.carried, std::slice::from_ref(&note));
        assert!(recovered.waiting.is_empty());
        let opts = RunOptions {
            message: Some(note.text.clone()),
            shown: Some(note.shown.clone()),
            shown_pictures: note.pictures.clone(),
            carried_notes: vec![carried.clone()],
            carried_display: Some(CarriedDisplay { request: None, asked: note.added }),
            asked: note.added,
            ..RunOptions::default()
        };
        let _ = run.feed.lock().unwrap().persist_initial_request(&opts, &recovered.carried).unwrap();
        if durable {
            assert!(dir.join(format!("{}.prompt.json", note.id)).is_file(), "displaying the initial request does not accept or consume it");
        }
        let mut worker = notes_worker(&ws, &run);
        worker.initial_notes = Some(Arc::new(Mutex::new(recovered.carried)));
        std::fs::create_dir(ws.root.join(BUILD_PROGRESS_FILE)).unwrap();
        let entry = crate::BackendEntry {
            config: crate::BackendConfig {
                name: "Unused".into(),
                kind: BackendKind::AgentCli,
                model: "unused".into(),
                base_url: None,
                ssh_host: None,
                enabled: true,
            },
            options: Default::default(),
        };
        assert!(worker.run(&mut ws, entry, None, None, super::super::KeptHistory::default(), &opts).is_err());
        std::fs::remove_dir(ws.root.join(BUILD_PROGRESS_FILE)).unwrap();
        assert_eq!(run.waiting(), std::slice::from_ref(&note), "preflight failure retains the initial batch");
        assert!(!run.has_new_pending_notes(&run.try_pending_notes().unwrap()), "the failed initial batch requires a manual retry");
        let newer = Note { id: note.id + 1, ..note.clone() };
        assert!(run.has_new_pending_notes(std::slice::from_ref(&newer)), "a genuinely new pending note may trigger a handoff");

        for refused in [true, false] {
            let batch = std::mem::take(&mut *run.notes.lock().unwrap());
            let pending = PendingNotes { notes: Arc::new(Mutex::new(batch)), waiting: run.notes.clone() };
            worker.sending_notes = Some(pending.notes.clone());
            let mut initial = Initial { refuse: refused, sent: 0 };
            let result = worker.converse(&mut ws, &mut initial, &note.text);
            assert_eq!(initial.sent, 1);
            if refused {
                assert!(result.is_err());
                assert!(!worker.accepted_in_turn);
                drop(pending);
                assert_eq!(run.try_pending_notes().unwrap(), std::slice::from_ref(&note));
                if durable {
                    let restarted = recover_notes(&ws, &run.inbox, false, std::slice::from_ref(&carried)).unwrap();
                    assert_eq!(restarted.carried, std::slice::from_ref(&note), "an adapter refusal retains the original durable payload");
                }
            } else {
                result.unwrap();
                assert!(worker.accepted_in_turn);
                drop(pending);
                assert!(run.waiting().is_empty());
                if durable {
                    assert!(
                        recover_notes(&ws, &run.inbox, false, std::slice::from_ref(&carried)).is_err(),
                        "accepted but unsettled initial prompts cannot automatically replay"
                    );
                }
                let returned = worker.give_back_taken(&ws, ToolError::new(ErrorCode::ProgramFailed, "The accepted turn was empty."));
                assert_eq!(returned.code, ErrorCode::ProgramFailed);
                assert_eq!(run.try_pending_notes().unwrap(), std::slice::from_ref(&note));
                let restarted = recover_notes(&ws, &run.inbox, false, std::slice::from_ref(&carried)).unwrap();
                assert_eq!(restarted.carried, std::slice::from_ref(&note), "a known empty turn can return the same delivery identity");
                let _ = run.feed.lock().unwrap().persist_initial_request(&opts, &restarted.carried).unwrap();
            }
        }
        assert_eq!(
            feed::load(&ws).iter().filter(|item| matches!(item, feed::FeedItem::User(user) if user.text() == note.shown)).count(),
            1,
            "preflight, refusal and an accepted empty turn do not duplicate the initial visible request"
        );
    }
}

#[test]
fn an_accepted_memory_only_note_is_not_returned_when_its_feed_cannot_be_saved() {
    struct Accepted {
        feed: PathBuf,
        sent: usize,
    }
    impl Conversation for Accepted {
        fn send(&mut self, text: &str) {
            self.try_send(text).unwrap();
        }
        fn try_send(&mut self, _: &str) -> Result<(), ToolError> {
            self.sent += 1;
            std::fs::create_dir(&self.feed).unwrap();
            Ok(())
        }
        fn session_lost(&self) -> bool {
            true // A local persistence error must not use an older lost-session flag.
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            panic!("the unconfirmed feed write must be reported before polling")
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(directory.path(), "Memory-only acceptance", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    let id = run.add_note("Keep the accepted request".into(), "Accepted request".into(), Vec::new());
    drop(copy);
    assert!(!notes::notes_dir(&ws.inbox_dir()).join(format!("{id}.json")).exists());
    let mut worker = notes_worker(&ws, &run);
    let added = worker.added(&mut ws, false, true).unwrap().unwrap();
    let mut agent = Accepted { feed: ws.root.join(feed::FEED_FILE), sent: 0 };
    let error = worker.turn_with_wait(&mut ws, &mut agent, &added.prompt, false, Some("A fresh prompt".into()), |_, _| panic!("no retry is due")).unwrap_err();
    assert_ne!(error.code, ErrorCode::ProgramFailed, "a storage error retains its local cause");
    assert!(worker.accepted_in_turn);
    assert_eq!(agent.sent, 1);
    drop(added);
    assert!(run.waiting().is_empty(), "acceptance consumes even a batch that never had a durable hand-over file");
    assert!(run.try_pending_notes().unwrap().is_empty(), "a failed feed write cannot turn an accepted request into another prompt");
    assert_eq!(worker.taken_in_turn.iter().map(|note| note.id).collect::<Vec<_>>(), [id]);
}

#[test]
fn a_failed_refusal_receipt_cannot_be_resubmitted_or_withdrawn_from_the_retained_run() {
    struct Refused {
        prepared: PathBuf,
        sent: usize,
    }
    impl Conversation for Refused {
        fn send(&mut self, text: &str) {
            let _ = self.try_send(text);
        }
        fn try_send(&mut self, _: &str) -> Result<(), ToolError> {
            self.sent += 1;
            std::fs::create_dir(&self.prepared).unwrap();
            Err(ToolError::invalid("The adapter refused before accepting the prompt."))
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            panic!("a refused prompt has no turn to poll")
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(directory.path(), "Refusal receipt", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    let id = run.add_note("Keep every word".into(), "My request".into(), vec![PathBuf::from("pictures/request.png")]);
    let original = run.waiting().pop().unwrap();
    let mut worker = notes_worker(&ws, &run);
    let added = worker.added(&mut ws, false, true).unwrap().unwrap();
    let dir = notes::notes_dir(&ws.inbox_dir());
    let mut agent = Refused { prepared: dir.join(format!("{id}.prompt.json")), sent: 0 };
    assert!(worker.converse(&mut ws, &mut agent, &added.prompt).is_err());
    assert!(!worker.accepted_in_turn);
    drop(added);
    assert_eq!(run.waiting(), std::slice::from_ref(&original));
    assert!(run.try_pending_notes().is_err(), "a failed refusal receipt cannot be treated as ordinary unsent words");
    assert!(run.try_unsend(id).is_err());
    assert_eq!(run.waiting(), std::slice::from_ref(&original));
    assert!(worker.added(&mut ws, false, true).is_err());
    assert_eq!(agent.sent, 1);
    std::fs::remove_dir(&agent.prepared).unwrap();
    assert!(recover_notes(&ws, &run.inbox, false, &[notes::Carried::from(&original)]).is_err());
    assert!(dir.join(format!("{id}.sending.json")).is_file(), "the complete request remains available for reconciliation");
    // This test knows the adapter refused. Once that refusal can be recorded, normal recovery resumes.
    notes::refuse_prompt(&dir, id).unwrap();
    let restored = recover_notes(&ws, &run.inbox, false, &[]).unwrap();
    assert_eq!(restored.waiting, [original]);
}

#[test]
fn a_failed_prepared_withdrawal_keeps_the_note_and_its_original_payload() {
    let directory = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(directory.path(), "Withdrawal", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    let id = run.add_note("Keep the draft".into(), "My draft".into(), vec![PathBuf::from("pictures/draft.png")]);
    let original = run.waiting().pop().unwrap();
    let mut worker = notes_worker(&ws, &run);
    let added = worker.added(&mut ws, false, true).unwrap().unwrap();
    drop(added);
    let dir = notes::notes_dir(&ws.inbox_dir());
    let path = dir.join(format!("{id}.prompt.json"));
    let kept = dir.join("kept-request");
    std::fs::rename(&path, &kept).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(run.try_unsend(id).is_err(), "storage failure must be reported before the draft is removed");
    assert_eq!(run.waiting(), std::slice::from_ref(&original));
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&kept, &path).unwrap();
    assert_eq!(run.try_unsend(id).unwrap(), Some(original));
    assert!(run.waiting().is_empty());
    assert!(recover_notes(&ws, &run.inbox, false, &[]).unwrap().waiting.is_empty(), "a successful withdrawal cannot revive after restart");
}

#[test]
fn a_restarted_worker_finishes_only_the_hook_answers_actually_delivered_and_keeps_one_feed_row() {
    use craft_anything_engine::questions::{self, AskedQuestion};
    use craft_anything_engine::workspace::WebsiteLanguage;

    for published in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(directory.path(), "Hook recovery", "Rebuild this website in French", TargetRef::None).unwrap();
        kind("website").record_requests(&mut ws, &[]).unwrap();
        let first = AskedQuestion { deep: false, ..AskedQuestion::new("Which part stays?".into(), "The header.".into(), true, "Fixture".into(), None, 0) };
        questions::add(&ws, first.clone()).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Translate the site into German".into(), "Translate the site into German".into(), Vec::new());
        let original = run.waiting().pop().unwrap();
        assert_eq!(original.questions, std::slice::from_ref(&first));
        let dir = notes::notes_dir(&ws.inbox_dir());
        assert_eq!(notes::claim(&dir).len(), 1);
        let mut worker = notes_worker(&ws, &run);
        let busy = Arc::new(CopyDuringNoteRelay { first: AtomicBool::new(true), in_request: true, held: Mutex::new(None) });
        let copy = if published {
            worker.self_check = Some((busy.clone(), 90.0));
            None
        } else {
            Some(ws.identity().unwrap().reserve_exclusive().unwrap())
        };
        worker.relay_read_notes(&mut ws).unwrap();
        assert_eq!(worker.pending_read.len(), 1);
        worker.stop.cancel();
        assert_eq!(worker.finish_read_notes(&mut ws).unwrap_err().code, ErrorCode::Cancelled);
        assert!(run.waiting().is_empty(), "hook-delivered words are not another prompt");
        drop(worker);
        drop(run);
        drop(copy);
        drop(busy.held.lock().unwrap().take());

        let second =
            AskedQuestion { deep: false, ..AskedQuestion::new("What changed afterwards?".into(), "Keep the footer.".into(), true, "Fixture".into(), None, 0) };
        questions::add(&ws, second.clone()).unwrap();
        let restarted = bare_run(&ws);
        let recovered = recover_notes(&ws, &restarted.inbox, false, &[]).unwrap();
        assert!(recovered.waiting.is_empty());
        assert_eq!(recovered.read.len(), 1);
        assert_eq!(recovered.read[0].id, id);
        assert_eq!(recovered.read[0].added, original.added, "recovery cannot make an old note a new request");
        assert_eq!(recovered.read[0].questions, [first]);
        let mut next = notes_worker(&ws, &restarted);
        let (tx, events) = std::sync::mpsc::channel();
        next.tx = tx;
        next.pending_read = recovered.read;
        next.self_check = Some((kind("website"), 90.0));
        next.finish_read_notes(&mut ws).unwrap();
        assert!(next.pending_read.is_empty());
        assert_eq!(questions::untold(&ws, false), [second], "a later answer was never part of the hook delivery");
        assert_eq!(Workspace::open(&ws.root).unwrap().manifest.website_language, Some(WebsiteLanguage::Requested { tag: "de".into() }));
        assert!(!notes::was_read(&dir, id));
        let history = feed::load(&ws);
        assert_eq!(
            history.iter().filter(|item| matches!(item, feed::FeedItem::User(user) if user.text() == original.shown)).count(),
            1,
            "both an unsaved delivery and an already saved delivery recover to exactly one row"
        );
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), usize::from(!published));
        assert!(restarted.waiting().is_empty());
    }
}

#[test]
fn no_note_submissions_validate_the_original_project_through_send_and_retry() {
    struct Accepted {
        identity: craft_anything_engine::workspace::ProjectIdentity,
        sent: usize,
    }
    impl Conversation for Accepted {
        fn send(&mut self, text: &str) {
            self.try_send(text).unwrap();
        }
        fn try_send(&mut self, _: &str) -> Result<(), ToolError> {
            self.sent += 1;
            assert_eq!(
                self.identity.reserve_exclusive().expect_err("a no-note adapter acceptance must retain the project reservation").code,
                ErrorCode::TimedOut
            );
            Ok(())
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            vec![AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 1,
                output_tokens: 1,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            }]
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    for retry in [false, true] {
        for replaced in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let mut ws = Workspace::create(directory.path(), "Original", "Build it", TargetRef::None).unwrap();
            let mut worker = check_worker(&ws, false);
            worker.inbox = Inbox::for_project(&ws, ws.inbox_dir());
            let mut agent = Accepted { identity: ws.identity().unwrap().clone(), sent: 0 };
            if replaced {
                ws.clone().delete().unwrap();
                Workspace::create_at(&ws.root, "Replacement", "Leave it alone", TargetRef::None, None).unwrap();
            }
            let result = worker.converse_turn(&mut ws, &mut agent, "No pending notes", retry, false);
            if replaced {
                assert_eq!(result.unwrap_err().code, ErrorCode::FileChanged);
                assert_eq!(agent.sent, 0, "replacement is rejected before the adapter sees the request");
            } else {
                result.unwrap();
                assert_eq!(agent.sent, 1);
            }
        }
    }
}

#[test]
fn startup_rejects_replacement_before_attach_and_before_app_creation() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    let worker = check_worker(&ws, false);
    worker.attach(&ws).unwrap();
    ws.clone().delete().unwrap();
    let replacement = Workspace::create_at(&ws.root, "Replacement", "Keep it", TargetRef::None, None).unwrap();
    assert!(!replacement.investigation_dir().join("project.toml").exists());
    assert_eq!(worker.attach(&ws).expect_err("startup attach must reject a replacement").code, ErrorCode::FileChanged);
    assert!(!replacement.investigation_dir().join("project.toml").exists());
    assert!(!replacement.app_dir().exists());
    assert_eq!(create_app_dir(&ws).expect_err("app directory creation must reject a replacement").code, ErrorCode::FileChanged);
    assert!(!replacement.app_dir().exists());
    let fresh = check_worker(&replacement, false);
    fresh.attach(&replacement).unwrap();
    create_app_dir(&replacement).unwrap();
    assert!(replacement.investigation_dir().join("project.toml").is_file());
    assert!(replacement.app_dir().is_dir());
}

#[test]
fn attached_app_evidence_keeps_its_owner_when_the_question_inbox_belongs_elsewhere() {
    use craft_anything_evidence::{Environment, EvidenceBuilder, Subject};
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    let questions = Workspace::create(dir.path(), "Questions", "Ask here", TargetRef::None).unwrap();
    let app = Engine::shared(craft_anything_engine::testing::session(), Vec::new());
    app.session().ext.insert(Arc::new(InboxDir::for_project(&questions)));
    let mut worker = check_worker(&ws, false);
    worker.engine = app.for_a_run(craft_anything_engine::testing::session);
    worker.attach(&ws).unwrap();
    let evidence = |number| EvidenceBuilder::new("fixture", Subject::default(), Environment::builtin(true)).result(json!({"number": number})).build().unwrap();
    app.session().record(evidence(1)).unwrap();
    refresh_investigation(&mut app.session(), &ws);
    assert_eq!(app.session().ext.get::<InboxDir>().unwrap().inbox.project_identity().unwrap(), Some(questions.identity().unwrap()));
    ws.clone().delete().unwrap();
    let replacement = Workspace::create_at(&ws.root, "Replacement", "Keep it", TargetRef::None, None).unwrap();
    assert_eq!(app.session().record(evidence(2)).expect_err("the app's captured investigation must reject a replacement").code, ErrorCode::FileChanged);
    assert_eq!(app.session().refresh_project().unwrap_err().code, ErrorCode::FileChanged);
    assert!(!replacement.investigation_dir().exists());
    let fresh = Project::create(&replacement.investigation_dir(), "Replacement", Purpose::default()).unwrap();
    app.session().open_project(fresh.clone()).unwrap();
    let item = evidence(3);
    app.session().record(item.clone()).unwrap();
    assert_eq!(fresh.load_evidence(&item.id).unwrap().id, item.id, "an explicit open does not retain the prior attachment");
}

#[test]
fn usage_retains_a_busy_turn_once_and_never_replays_it_into_a_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    let mut worker = check_worker(&ws, false);
    worker.usage = Some(UsageClock { identity: ws.identity().unwrap().clone(), since: Instant::now(), pending: ProjectUsage::default() });
    let turn = AgentEvent::TurnDone {
        backend: "fixture".into(),
        input_tokens: 17,
        output_tokens: 9,
        tokens_unknown: true,
        cost_usd: Some(0.5),
        cost_is_estimate: false,
    };
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    worker.record_usage(Some(&turn));
    let pending = worker.usage.as_ref().unwrap().pending.clone();
    assert!(pending.used_anything(), "the reported sample waits for the source reservation");
    drop(copy);
    worker.finish_usage();
    let saved = ProjectUsage::read(&ws.root).known().unwrap();
    assert_eq!((saved.input_tokens, saved.output_tokens), (17, 9));
    assert_eq!((saved.cost_usd, saved.api_billed_usd, saved.priced, saved.tokens_incomplete), (0.5, 0.5, true, true));
    assert!(saved.work_ms >= pending.work_ms);
    worker.record_usage(None);
    let again = ProjectUsage::read(&ws.root).known().unwrap();
    assert_eq!((again.tokens(), again.cost_usd), (saved.tokens(), saved.cost_usd), "a flushed turn is not counted twice");
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    worker.record_usage(Some(&turn));
    drop(copy);
    ws.clone().delete().unwrap();
    let replacement = Workspace::create_at(&ws.root, "Replacement", "Keep it", TargetRef::None, None).unwrap();
    worker.finish_usage();
    assert!(!replacement.root.join(craft_anything_engine::workspace::USAGE_FILE).exists());
}

#[test]
fn stopping_a_busy_usage_flush_ends_its_wait_without_acknowledging_the_sample() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    let mut worker = check_worker(&ws, false);
    worker.usage = Some(UsageClock { identity: ws.identity().unwrap().clone(), since: Instant::now(), pending: ProjectUsage::default() });
    worker.usage.as_mut().unwrap().record(Some(&AgentEvent::TurnDone {
        backend: "fixture".into(),
        input_tokens: 17,
        output_tokens: 9,
        tokens_unknown: false,
        cost_usd: Some(0.5),
        cost_is_estimate: false,
    }));
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    worker.stop.cancel();
    let pending = std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            worker.finish_usage();
            let _ = tx.send(worker.usage.unwrap().pending);
        });
        let pending = rx.recv_timeout(Duration::from_secs(10));
        // Release the fixture even if the old, uncancellable loop is restored: its worker
        // can then exit before this assertion fails, rather than hanging the test process.
        drop(copy);
        pending
    })
    .expect("a stopped run must finish its current reservation attempt without retrying");
    assert_eq!((pending.input_tokens, pending.output_tokens, pending.cost_usd), (17, 9, 0.5));
    assert!(!ws.root.join(craft_anything_engine::workspace::USAGE_FILE).exists());
}

#[test]
fn a_busy_note_poll_keeps_waiting_notes_and_a_deleted_owner_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    let mut worker = check_worker(&ws, false);
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    worker.relay_read_notes(&mut ws).expect("busy initial note polling must defer without stopping the build");
    drop(copy);
    let run = bare_run(&ws);
    run.add_note("A new request".into(), "A new request".into(), Vec::new());
    notes::claim(&notes::notes_dir(&ws.inbox_dir()));
    let mut worker = notes_worker(&ws, &run);
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    let before = worker.notes.lock().unwrap().len();
    assert!(before > 0);
    worker.relay_read_notes(&mut ws).unwrap();
    assert!(worker.notes.lock().unwrap().is_empty(), "a claimed note is not an unsent request");
    assert_eq!(worker.pending_read.len(), before, "its acknowledgement waits for the copy");
    drop(copy);
    worker.relay_read_notes(&mut ws).unwrap();
    assert!(worker.notes.lock().unwrap().is_empty());
    ws.clone().delete().unwrap();
    assert_ne!(worker.relay_read_notes(&mut ws).unwrap_err().code, ErrorCode::TimedOut);
}

/// Start a copy after the polling reservation has been released, before either a request's
/// manifest update or its read-marker acknowledgement. The fixture holds a real OS lock.
struct CopyDuringNoteRelay {
    first: AtomicBool,
    in_request: bool,
    held: Mutex<Option<craft_anything_engine::workspace::ProjectGuard>>,
}

impl TargetKind for CopyDuringNoteRelay {
    fn id(&self) -> &'static str {
        "fixture"
    }
    fn words(&self) -> KindWords {
        kind("website").words()
    }
    fn detect(&self, _cx: &DetectCx) -> Option<u32> {
        None
    }
    fn default_stack(&self, _cx: &DetectCx) -> &'static str {
        "fixture"
    }
    fn goal(&self) -> &'static str {
        "fixture"
    }
    fn checks(&self, _ws: &Workspace) -> Vec<Box<dyn Check>> {
        Vec::new()
    }
    fn record_requests(&self, ws: &mut Workspace, _requests: &[&str]) -> Result<(), ToolError> {
        if self.first.swap(false, Ordering::SeqCst) {
            *self.held.lock().unwrap() = Some(ws.identity()?.reserve_exclusive()?);
            if self.in_request {
                return ws.save();
            }
        }
        Ok(())
    }
}

#[test]
fn note_relay_defers_a_copy_started_after_polling_without_consuming_or_replaying_notes() {
    for in_request in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
        let run = bare_run(&ws);
        run.add_note("First request".into(), "First request".into(), Vec::new());
        run.add_note("Second request".into(), "Second request".into(), Vec::new());
        let claimed = notes::claim(&notes::notes_dir(&ws.inbox_dir()));
        assert_eq!(claimed.len(), 2);
        let mut worker = notes_worker(&ws, &run);
        let kind = Arc::new(CopyDuringNoteRelay { first: AtomicBool::new(true), in_request, held: Mutex::new(None) });
        worker.self_check = Some((kind.clone(), 1.0));
        worker.relay_read_notes(&mut ws).expect("a copy begun after note polling must defer without stopping the build");
        assert!(worker.notes.lock().unwrap().is_empty(), "already delivered notes cannot return to the unsent queue");
        assert_eq!(worker.pending_read.len(), 2, "a busy stage keeps both acknowledgements pending");
        assert_eq!(worker.taken_in_turn.len(), 2, "a lost conversation can still return what its hook already took");
        drop(kind.held.lock().unwrap().take());
        worker.relay_read_notes(&mut ws).unwrap();
        assert!(worker.notes.lock().unwrap().is_empty());
        assert_eq!(worker.taken_in_turn.len(), 2);
        worker.relay_read_notes(&mut ws).unwrap();
        assert_eq!(worker.taken_in_turn.len(), 2, "retrying does not replay acknowledged notes");
    }
}

#[test]
fn unsent_notes_survive_a_busy_cleanup_and_are_consumed_only_after_send() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(dir.path(), "Pending notes", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    let id = run.add_note("Keep this memory-only request".into(), "Keep this request".into(), Vec::new());
    let first = run.waiting().pop().unwrap();
    assert!(!notes::notes_dir(&ws.inbox_dir()).join(format!("{id}.json")).exists(), "the busy hand-over left only the in-memory note");
    let mut worker = notes_worker(&ws, &run);
    let (tx, rx) = std::sync::mpsc::channel();
    worker.tx = tx;
    let later = Note { id: id + 1, text: "And this later request".into(), shown: "Later request".into(), ..first.clone() };
    let pending = worker.take_pending_notes().unwrap();
    assert!(run.waiting().is_empty(), "the later note arrives after the batch is drained");
    worker.notes.lock().unwrap().push(later.clone());
    let error = match worker.prepare_notes(&mut ws, true, true, pending) {
        Err(error) => error,
        Ok(_) => panic!("cleanup must wait for the active copy"),
    };
    assert_eq!(error.code, ErrorCode::TimedOut);
    drop(copy);
    assert_eq!(run.waiting(), [first.clone(), later.clone()], "failed cleanup restores older notes ahead of new arrivals");
    assert!(!rx.try_iter().any(|event| matches!(event, RunEvent::Note { .. })), "unsent notes must not appear as delivered");
    let invalid = notes::notes_dir(&ws.inbox_dir()).join(format!("{id}.json"));
    std::fs::create_dir_all(&invalid).unwrap();
    assert!(worker.added(&mut ws, true, true).is_err(), "an undeletable hand-over cannot count as owning the note");
    assert_eq!(run.waiting(), [first.clone(), later.clone()]);
    std::fs::remove_dir(&invalid).unwrap();
    let added = worker.added(&mut ws, true, true).unwrap().unwrap();
    assert!(added.prompt.contains(&first.text) && added.prompt.contains(&later.text));
    assert!(!rx.try_iter().any(|event| matches!(event, RunEvent::Note { .. })), "preparing a prompt does not deliver it");
    deliver_added(&mut worker, &mut ws, &added);
    drop(added);
    assert!(run.waiting().is_empty(), "an accepted prompt consumes its batch instead of restoring it");
    assert_eq!(rx.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 2, "each accepted note is published once");
}

#[test]
fn the_last_claimed_notes_are_acknowledged_when_no_prompt_remains() {
    use craft_anything_engine::questions::{self, AskedQuestion};
    use craft_anything_engine::workspace::WebsiteLanguage;

    for stage in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Site", "Rebuild this website in French", TargetRef::None).unwrap();
        let website = kind("website");
        website.record_requests(&mut ws, &[]).unwrap();
        let asked = AskedQuestion { deep: false, ..AskedQuestion::new("What should stay?".into(), "The layout.".into(), true, "Fixture".into(), None, 0) };
        questions::add(&ws, asked).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Translate the site into German".into(), "Translate the site into German".into(), Vec::new());
        let note_dir = notes::notes_dir(&ws.inbox_dir());
        assert_eq!(notes::claim(&note_dir).len(), 1);
        assert_eq!(questions::untold(&ws, false).len(), 1);
        let mut worker = notes_worker(&ws, &run);
        let during_ack = Arc::new(CopyDuringNoteRelay { first: AtomicBool::new(true), in_request: false, held: Mutex::new(None) });
        let selected: Arc<dyn TargetKind> = if stage == 2 { during_ack.clone() } else { website };
        worker.self_check = Some((selected, 90.0));
        if stage == 1 {
            let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
            worker.relay_read_notes(&mut ws).unwrap();
            assert!(run.waiting().is_empty());
            assert!(worker.added(&mut ws, false, true).unwrap().is_none());
            assert_eq!(worker.pending_read.len(), 1, "busy acknowledgements stay separate from unsent requests");
            assert!(notes::was_read(&note_dir, id));
            drop(copy);
        }
        if stage == 2 {
            assert!(worker.added(&mut ws, false, true).unwrap().is_none());
            assert!(run.waiting().is_empty());
            assert_eq!(worker.pending_read.len(), 1, "a busy Just-ask acknowledgement must retain its delivered notes");
            assert!(notes::was_read(&note_dir, id));
            assert_eq!(questions::untold(&ws, false).len(), 1, "the question is not acknowledged while its reservation is busy");
            drop(during_ack.held.lock().unwrap().take());
        }
        assert!(worker.added(&mut ws, false, true).unwrap().is_none());
        assert!(worker.pending_read.is_empty(), "a final no-prompt result must acknowledge delivered notes");
        assert!(!notes::was_read(&note_dir, id));
        assert!(questions::untold(&ws, false).is_empty(), "the hook also delivered the attached Just-ask answers");
        if stage != 2 {
            assert_eq!(Workspace::open(&ws.root).unwrap().manifest.website_language, Some(WebsiteLanguage::Requested { tag: "de".into() }));
        }
        assert!(run.take_notes().is_empty(), "acknowledgement never requeues an already delivered note");
    }
}

#[test]
fn a_ready_run_finishes_the_last_busy_hook_acknowledgement_and_can_still_stop() {
    use crate::agent::tests::Scripted;
    use crate::agent::{ApiConversation, EngineHost, LoopConfig, ModelSlot};
    use craft_anything_engine::questions::{self, AskedQuestion};
    use craft_anything_engine::workspace::WebsiteLanguage;

    struct LastNoteCheck {
        notes: Arc<Mutex<Vec<Note>>>,
        note: Note,
    }
    impl Check for LastNoteCheck {
        fn id(&self) -> &'static str {
            "last-note"
        }
        fn run(&self, cx: &mut CheckCx) -> Result<CheckResult, ToolError> {
            let dir = notes::notes_dir(&cx.ws.inbox_dir());
            let left = notes::Carried::from(&self.note);
            notes::hand_over(&dir, self.note.id, &self.note.text, Some(&left.note))?;
            self.notes.lock().unwrap().push(self.note.clone());
            assert_eq!(notes::claim(&dir), std::slice::from_ref(&self.note.text));
            Ok(CheckResult::new(self.id(), cx.round, true, "The build works."))
        }
    }
    struct LastNoteKind {
        notes: Arc<Mutex<Vec<Note>>>,
        note: Note,
        busy_once: AtomicBool,
        held: Mutex<Option<craft_anything_engine::workspace::ProjectGuard>>,
        finishing: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        terminal: AtomicBool,
        deferred: AtomicBool,
    }
    impl TargetKind for LastNoteKind {
        fn id(&self) -> &'static str {
            "last-note-kind"
        }
        fn words(&self) -> KindWords {
            kind("website").words()
        }
        fn detect(&self, _: &DetectCx) -> Option<u32> {
            Some(u32::MAX)
        }
        fn default_stack(&self, _: &DetectCx) -> &'static str {
            "Rust (console)"
        }
        fn goal(&self) -> &'static str {
            "a website"
        }
        fn checks(&self, _: &Workspace) -> Vec<Box<dyn Check>> {
            if self.held.lock().unwrap().is_some() {
                self.terminal.store(true, Ordering::SeqCst);
            }
            vec![Box::new(LastNoteCheck { notes: self.notes.clone(), note: self.note.clone() })]
        }
        fn record_requests(&self, ws: &mut Workspace, requests: &[&str]) -> Result<(), ToolError> {
            if requests.contains(&self.note.shown.as_str()) && self.busy_once.swap(false, Ordering::SeqCst) {
                *self.held.lock().unwrap() = Some(ws.identity()?.reserve_exclusive()?);
            }
            let result = kind("website").record_requests(ws, requests);
            if self.terminal.load(Ordering::SeqCst) && result.as_ref().is_err_and(|error| error.code == ErrorCode::TimedOut) {
                self.deferred.store(true, Ordering::SeqCst);
                if let Some(tx) = self.finishing.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
            }
            result
        }
    }

    for stopped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Site", "Rebuild this website in French", TargetRef::None).unwrap();
        std::fs::create_dir_all(ws.capture_dir()).unwrap();
        ws.manifest.stack = "Rust (console)".into();
        ws.manifest.capture_deep = Some(false);
        ws.manifest.awaiting_check = true;
        ws.save().unwrap();
        let asked = AskedQuestion { deep: false, ..AskedQuestion::new("What should stay?".into(), "The layout.".into(), true, "Fixture".into(), None, 0) };
        questions::add(&ws, asked.clone()).unwrap();
        let mut worker = check_worker(&ws, false);
        let stop = worker.stop.clone();
        let (tx, events) = std::sync::mpsc::channel();
        worker.tx = tx;
        let (tx, ready) = std::sync::mpsc::channel();
        let last = Arc::new(LastNoteKind {
            notes: worker.notes.clone(),
            note: Note {
                id: 901,
                text: "Translate the site into German".into(),
                shown: "Translate the site into German".into(),
                pictures: Vec::new(),
                questions: vec![asked],
                added: std::time::SystemTime::now(),
            },
            busy_once: AtomicBool::new(true),
            held: Mutex::new(None),
            finishing: Mutex::new(Some(tx)),
            terminal: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
        });
        let seen = Arc::default();
        let slot = ModelSlot {
            name: "Scripted".into(),
            model: Box::new(Scripted { turns: Default::default(), seen: Arc::clone(&seen) }),
            local: true,
            effort: None,
            max_turns: 10,
            context_tokens: 0,
            tools: Default::default(),
        };
        let api = ApiConversation::start(Arc::new(EngineHost(worker.engine.clone())), vec![slot], LoopConfig::default()).unwrap();
        let entry = crate::BackendEntry {
            config: crate::BackendConfig {
                name: "Scripted".into(),
                kind: BackendKind::OpenaiCompatible,
                model: "scripted".into(),
                base_url: None,
                ssh_host: None,
                enabled: true,
            },
            options: Default::default(),
        };
        let mut opts = RunOptions::default();
        opts.kinds.register(last.clone());
        let (result, worker, ws) = std::thread::scope(|scope| {
            let running = scope.spawn(move || {
                let result = worker.run(&mut ws, entry, Some(api), None, super::super::KeptHistory { in_mode: true, elsewhere: false }, &opts);
                (result, worker, ws)
            });
            let finishing = ready.recv_timeout(Duration::from_secs(15));
            if stopped || finishing.is_err() {
                stop.cancel();
            }
            drop(last.held.lock().unwrap().take());
            let result = running.join().unwrap();
            finishing.expect("the final no-prompt acknowledgement must meet the copy reservation");
            assert!(last.deferred.load(Ordering::SeqCst), "the terminal acknowledgement must actually defer before the copy is released");
            result
        });
        assert!(seen.lock().unwrap().is_empty(), "a hook-delivered note never starts another prompt");
        assert!(worker.notes.lock().unwrap().is_empty());
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1);
        if stopped {
            assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
            assert_ne!(Workspace::open(&ws.root).unwrap().manifest.status, Status::Ready);
            assert_eq!(questions::untold(&ws, false).is_empty(), worker.pending_read.is_empty(), "an acknowledgement may finish while cancellation waits");
        } else {
            result.unwrap();
            assert!(worker.pending_read.is_empty(), "success cannot drop the last deferred acknowledgement");
            assert!(questions::untold(&ws, false).is_empty());
            assert!(!notes::was_read(&notes::notes_dir(&ws.inbox_dir()), 901));
            let saved = Workspace::open(&ws.root).unwrap();
            assert_eq!(saved.manifest.status, Status::Ready);
            assert_eq!(saved.manifest.website_language, Some(WebsiteLanguage::Requested { tag: "de".into() }));
        }
    }
}

#[test]
fn older_hook_settings_finish_before_a_newer_prompt_including_busy_acknowledgement() {
    use craft_anything_engine::workspace::WebsiteLanguage;

    struct LanguageWithBusyAck {
        website: Arc<dyn TargetKind>,
        busy_once: AtomicBool,
        held: Mutex<Option<craft_anything_engine::workspace::ProjectGuard>>,
    }
    impl TargetKind for LanguageWithBusyAck {
        fn id(&self) -> &'static str {
            "fixture"
        }
        fn words(&self) -> KindWords {
            self.website.words()
        }
        fn detect(&self, _: &DetectCx) -> Option<u32> {
            None
        }
        fn default_stack(&self, _: &DetectCx) -> &'static str {
            "fixture"
        }
        fn goal(&self) -> &'static str {
            "fixture"
        }
        fn checks(&self, _: &Workspace) -> Vec<Box<dyn Check>> {
            Vec::new()
        }
        fn record_requests(&self, ws: &mut Workspace, requests: &[&str]) -> Result<(), ToolError> {
            self.website.record_requests(ws, requests)?;
            if requests.contains(&"Translate the site into German") && self.busy_once.swap(false, Ordering::SeqCst) {
                *self.held.lock().unwrap() = Some(ws.identity()?.reserve_exclusive()?);
            }
            Ok(())
        }
    }
    for busy in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Site", "Rebuild this website in French", TargetRef::None).unwrap();
        let run = bare_run(&ws);
        run.add_note("Translate the site into German".into(), "Translate the site into German".into(), Vec::new());
        assert_eq!(notes::claim(&notes::notes_dir(&ws.inbox_dir())).len(), 1);
        let newer = run.add_note("Translate the site into Spanish".into(), "Translate the site into Spanish".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let language = Arc::new(LanguageWithBusyAck { website: kind("website"), busy_once: AtomicBool::new(busy), held: Mutex::new(None) });
        worker.self_check = Some((language.clone(), 90.0));
        let first = worker.added(&mut ws, false, true);
        let added = if busy {
            assert!(matches!(first, Err(ref error) if error.code == ErrorCode::TimedOut), "a newer request waits for the old acknowledgement");
            assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [newer]);
            assert_eq!(worker.pending_read.len(), 1);
            drop(language.held.lock().unwrap().take());
            worker.added(&mut ws, false, true).unwrap().unwrap()
        } else {
            first.unwrap().unwrap()
        };
        assert!(worker.pending_read.is_empty());
        assert_eq!(Workspace::open(&ws.root).unwrap().manifest.website_language, Some(WebsiteLanguage::Requested { tag: "es".into() }));
        worker.relay_read_notes(&mut ws).unwrap();
        assert_eq!(
            Workspace::open(&ws.root).unwrap().manifest.website_language,
            Some(WebsiteLanguage::Requested { tag: "es".into() }),
            "late cleanup cannot overwrite the newer setting"
        );
        deliver_added(&mut worker, &mut ws, &added);
        drop(added);
        assert!(run.take_notes().is_empty());
    }
}

#[test]
fn a_newer_prepared_note_survives_a_restart_after_an_older_hook_ack_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(dir.path(), "Pending notes", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    run.add_note("The earlier hook request".into(), "Earlier".into(), Vec::new());
    let note_dir = notes::notes_dir(&ws.inbox_dir());
    assert_eq!(notes::claim(&note_dir).len(), 1);
    let newer = run.add_note("Keep the newer request".into(), "Newer".into(), vec![PathBuf::from("pictures/newer.png")]);
    let expected = notes::Carried::from(run.waiting().iter().find(|note| note.id == newer).unwrap()).note;
    let mut worker = notes_worker(&ws, &run);
    let kind = Arc::new(CopyDuringNoteRelay { first: AtomicBool::new(true), in_request: true, held: Mutex::new(None) });
    worker.self_check = Some((kind.clone(), 90.0));
    let result = worker.added(&mut ws, false, true);
    assert!(matches!(result, Err(error) if error.code == ErrorCode::TimedOut));
    assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [newer]);
    assert_eq!(worker.pending_read.len(), 1);
    assert!(notes::claim(&note_dir).is_empty(), "the hook cannot steal a locally prepared request");
    drop(kind.held.lock().unwrap().take());
    drop(worker);
    drop(run);
    assert_eq!(notes::take_left(&note_dir, true), [expected], "closing the app must not lose an originally durable unaccepted request");
}

#[test]
fn a_refused_fresh_session_returns_the_lost_sessions_notes_once() {
    struct LostThenRefused {
        attempts: usize,
        empty_first: bool,
        lost: bool,
    }
    impl Conversation for LostThenRefused {
        fn send(&mut self, text: &str) {
            let _ = self.try_send(text);
        }
        fn try_send(&mut self, _: &str) -> Result<(), ToolError> {
            self.attempts += 1;
            self.lost = false;
            if self.attempts == 2 + usize::from(self.empty_first) {
                return Err(ToolError::invalid("The fresh worker could not start."));
            }
            Ok(())
        }
        fn session_lost(&self) -> bool {
            self.lost
        }
        fn last_turn_empty(&self) -> bool {
            self.empty_first && self.attempts == 1
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            self.lost = !self.last_turn_empty();
            let mut events = Vec::new();
            if self.lost {
                events.push(AgentEvent::Error { message: "The saved session is gone.".into(), remediation: None, log: None });
            }
            events.push(AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            });
            events
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    for empty_first in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Fresh session", "Build it", TargetRef::None).unwrap();
        std::fs::create_dir_all(ws.app_dir()).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Keep this unreceived request".into(), "Keep the request".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let (tx, events) = std::sync::mpsc::channel();
        worker.tx = tx;
        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let mut agent = LostThenRefused { attempts: 0, empty_first, lost: false };
        let error = worker
            .builder_turn(&mut ws, &mut agent, &added.prompt, false, Some("Fresh project context".into()), &mut AppFingerprintCache::default())
            .unwrap_err();
        assert_eq!(error.message, "The fresh worker could not start.");
        assert_eq!(agent.attempts, 2 + usize::from(empty_first));
        drop(added);
        assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [id]);
        let again = worker.added(&mut ws, false, true).unwrap().unwrap();
        deliver_added(&mut worker, &mut ws, &again);
        drop(again);
        assert!(run.take_notes().is_empty());
        assert_eq!(
            events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(),
            1,
            "a refused fresh submission does not duplicate delivery on resend"
        );
    }
}

#[test]
fn cancellation_during_a_pre_submit_scan_preserves_the_unreceived_notes() {
    struct Empty {
        sends: usize,
    }
    impl Conversation for Empty {
        fn send(&mut self, _: &str) {
            self.sends += 1;
        }
        fn last_turn_empty(&self) -> bool {
            true
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            vec![AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            }]
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    for retry in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Cancelled scan", "Build it", TargetRef::None).unwrap();
        std::fs::create_dir_all(ws.app_dir()).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Keep this request".into(), "Keep this request".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let mut agent = Empty { sends: 0 };
        let mut fingerprints = AppFingerprintCache::default();
        let mut scans = 0;
        let error = worker
            .builder_turn_scanning(&mut ws, &mut agent, &added.prompt, false, None, |ws, stop| {
                scans += 1;
                if scans == if retry { 3 } else { 1 } {
                    stop.cancel();
                }
                fingerprints.scan(ws, stop)
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert_eq!(agent.sends, usize::from(retry), "the cancelled scan cannot start another turn");
        drop(added);
        assert_eq!(
            run.take_notes().iter().map(|note| note.id).collect::<Vec<_>>(),
            [id],
            "notes remain available before the first send and after an empty attempt"
        );
    }
}

#[test]
fn cancellation_during_a_post_turn_scan_returns_the_accepted_notes_and_their_answers() {
    cancelled_empty_turn_preserves_its_delivery(false);
}

#[test]
fn cancellation_with_an_empty_turn_done_preserves_the_delivery_across_restart() {
    cancelled_empty_turn_preserves_its_delivery(true);
}

fn cancelled_empty_turn_preserves_its_delivery(cancel_in_poll: bool) {
    use craft_anything_engine::questions::{self, AskedQuestion};

    struct Empty {
        sends: usize,
        cancel_in_poll: Option<CancelToken>,
    }
    impl Conversation for Empty {
        fn send(&mut self, _: &str) {
            self.sends += 1;
        }
        fn last_turn_empty(&self) -> bool {
            true
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            if let Some(stop) = &self.cancel_in_poll {
                stop.cancel();
            }
            vec![AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            }]
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(dir.path(), "Cancelled scan", "Build it", TargetRef::None).unwrap();
    std::fs::create_dir_all(ws.app_dir()).unwrap();
    let asked = AskedQuestion { deep: false, ..AskedQuestion::new("What should stay?".into(), "The layout.".into(), true, "Fixture".into(), None, 0) };
    questions::add(&ws, asked).unwrap();
    let run = bare_run(&ws);
    let pictures = if cancel_in_poll { vec![PathBuf::from("pictures/request.png")] } else { Vec::new() };
    let id = run.add_note("Keep this request".into(), "Keep this request".into(), pictures);
    let original = run.waiting().into_iter().find(|note| note.id == id).unwrap();
    let mut worker = notes_worker(&ws, &run);
    let (tx, events) = std::sync::mpsc::channel();
    worker.tx = tx;
    let added = worker.added(&mut ws, false, true).unwrap().unwrap();
    let mut agent = Empty { sends: 0, cancel_in_poll: cancel_in_poll.then(|| worker.stop.clone()) };
    let mut fingerprints = AppFingerprintCache::default();
    let mut scans = 0;
    let result = worker.builder_turn_scanning(&mut ws, &mut agent, &added.prompt, false, None, |ws, stop| {
        scans += 1;
        if !cancel_in_poll && scans == 2 {
            stop.cancel();
        }
        fingerprints.scan(ws, stop)
    });
    if result.is_ok() {
        questions::mark_told(&ws, &added.questions).unwrap();
    }
    if cancel_in_poll {
        assert_eq!(result.expect_err("Stop after an empty TurnDone must still cancel the run").code, ErrorCode::Cancelled);
        assert_eq!((scans, agent.sends), (1, 1), "the completed empty turn stops before another scan or submission");
    } else {
        assert_eq!(result.expect_err("a cancelled scan cannot masquerade as changed files").code, ErrorCode::Cancelled);
        assert_eq!((scans, agent.sends), (2, 1), "the accepted empty turn is not retried after cancellation");
    }
    drop(added);
    let returned = run.try_take_notes().unwrap();
    if cancel_in_poll {
        assert_eq!(
            returned,
            std::slice::from_ref(&original),
            "an empty TurnDone followed by Stop must return the original accepted note"
        );
    }
    assert_eq!(returned.iter().map(|note| note.id).collect::<Vec<_>>(), [id]);
    assert_eq!(returned[0].questions.len(), 1);
    assert_eq!(questions::untold(&ws, false).len(), 1, "the caller cannot acknowledge answers after a cancelled turn");
    assert!(run.waiting().is_empty());
    assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1);
    let expected = returned[0].clone();
    drop(worker);
    drop(run);
    let restarted = bare_run(&ws);
    let recovered = recover_notes(&ws, &restarted.inbox, false, &[]).unwrap();
    assert_eq!(recovered.waiting, std::slice::from_ref(&expected), "closing Craft cannot discard the returned accepted-empty request");
    assert!(recovered.returned.contains(&id));
    assert!(recovered.read.is_empty());
    *restarted.notes.lock().unwrap() = recovered.waiting;
    *restarted.returned_notes.lock().unwrap() = recovered.returned;
    let mut next = notes_worker(&ws, &restarted);
    let (tx, next_events) = std::sync::mpsc::channel();
    next.tx = tx;
    let added = next.added(&mut ws, false, true).unwrap().unwrap();
    deliver_added(&mut next, &mut ws, &added);
    drop(added);
    assert!(restarted.waiting().is_empty());
    let settled = recover_notes(&ws, &restarted.inbox, false, &[]).unwrap();
    assert!(settled.waiting.is_empty() && settled.read.is_empty(), "a successful resend consumes the returned durable record");
    assert_eq!(next_events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 0, "resending the same delivery cannot add a second row");
    assert_eq!(feed::load(&ws).iter().filter(|item| matches!(item, feed::FeedItem::User(user) if user.text() == expected.shown)).count(), 1);
}

#[test]
fn two_empty_builder_attempts_return_prepared_notes_but_a_successful_retry_consumes_once() {
    #[derive(Clone, Copy)]
    enum Second {
        Empty,
        Reply,
        Refused,
        Cancelled,
        AcceptedFailure,
    }
    struct EmptyThenReply {
        attempts: usize,
        sent: Vec<String>,
        second: Second,
    }
    impl Conversation for EmptyThenReply {
        fn send(&mut self, text: &str) {
            let _ = self.try_send(text);
        }
        fn try_send(&mut self, text: &str) -> Result<(), ToolError> {
            self.attempts += 1;
            if self.attempts == 2 {
                match self.second {
                    Second::Refused => return Err(ToolError::invalid("The second prompt was refused.")),
                    Second::Cancelled => return Err(ToolError::new(ErrorCode::Cancelled, "Stopped before accepting another prompt.")),
                    _ => {}
                }
            }
            self.sent.push(text.into());
            Ok(())
        }
        fn last_turn_empty(&self) -> bool {
            matches!(self.second, Second::Empty) || self.sent.len() == 1
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            let mut events = Vec::new();
            if !self.last_turn_empty() {
                events.push(if matches!(self.second, Second::AcceptedFailure) {
                    AgentEvent::Error { message: "The accepted turn failed.".into(), remediation: None, log: None }
                } else {
                    AgentEvent::TextDelta { text: "Built it.".into() }
                });
            }
            events.push(AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            });
            events
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    for second in [Second::Empty, Second::Reply, Second::Refused, Second::Cancelled, Second::AcceptedFailure] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Empty turns", "Build it", TargetRef::None).unwrap();
        std::fs::create_dir_all(ws.app_dir()).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Keep the unreceived request".into(), "Keep this request".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let (tx, events) = std::sync::mpsc::channel();
        worker.tx = tx;
        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let mut agent = EmptyThenReply { attempts: 0, sent: Vec::new(), second };
        let result = worker.builder_turn(&mut ws, &mut agent, &added.prompt, false, None, &mut AppFingerprintCache::default());
        assert_eq!(agent.attempts, 2, "the same builder invocation retries an empty result once");
        assert_eq!(agent.sent.len(), if matches!(second, Second::Refused | Second::Cancelled) { 1 } else { 2 });
        assert!(agent.sent.iter().all(|text| text == &added.prompt));
        drop(added);
        match second {
            Second::Reply => {
                assert_eq!(result.unwrap(), "Built it.");
                assert!(run.take_notes().is_empty());
            }
            Second::AcceptedFailure => {
                assert_eq!(result.unwrap_err().message, "The accepted turn failed.");
                assert!(run.take_notes().is_empty(), "an accepted retry's failure must not replay its request");
                let recovered = recover_notes(&ws, &run.inbox, false, &[]).unwrap();
                assert!(recovered.waiting.is_empty() && recovered.read.is_empty(), "a completed nonempty failure cannot block the next run as uncertain");
            }
            _ => {
                assert_eq!(
                    result.unwrap_err().message,
                    match second {
                        Second::Empty => EMPTY_TURN,
                        Second::Refused => "The second prompt was refused.",
                        _ => "Stopped before accepting another prompt.",
                    }
                );
                assert_eq!(run.take_notes().iter().map(|note| note.id).collect::<Vec<_>>(), [id], "two empty attempts must return their prepared notes");
            }
        }
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1, "one invocation records its accepted request once");
        assert!(run.returned_notes.lock().unwrap().is_empty());
    }
}

#[test]
fn refused_api_submissions_preserve_notes_until_send_or_retry_is_accepted() {
    use crate::agent::tests::mailbox_conversation;

    for retry in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Refused prompt", "Build it", TargetRef::None).unwrap();
        let run = bare_run(&ws);
        let id = run.add_note("Keep the refused request".into(), "Keep this request".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let (tx, events) = std::sync::mpsc::channel();
        worker.tx = tx;
        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let (mut closed, requests, _output) = mailbox_conversation();
        drop(requests);
        let error = worker.converse_turn(&mut ws, &mut closed, &added.prompt, retry, false).unwrap_err();
        assert_eq!(error.message, "The assistant isn't running any more.");
        assert!(closed.poll().is_empty(), "a checked refusal must not leave turn events for the next attempt");
        assert!(!closed.is_busy());
        closed.send("event-only send");
        assert_eq!(closed.poll().iter().filter(|event| matches!(event, AgentEvent::Error { .. })).count(), 1);
        closed.retry("event-only retry");
        assert_eq!(closed.poll().iter().filter(|event| matches!(event, AgentEvent::Error { .. })).count(), 1);
        drop(added);
        assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [id], "a locally refused submission must keep its prepared notes");
        assert!(notes::notes_dir(&ws.inbox_dir()).join(format!("{id}.prompt.json")).is_file(), "the refused request also remains durable");
        assert!(!events.try_iter().any(|event| matches!(event, RunEvent::Note { .. })));

        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let (mut accepted, requests, output) = mailbox_conversation();
        output
            .send(AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            })
            .unwrap();
        worker.converse_turn(&mut ws, &mut accepted, &added.prompt, retry, false).unwrap();
        assert_eq!(requests.try_recv().unwrap(), (!retry).then(|| added.prompt.clone()));
        drop(added);
        assert!(run.take_notes().is_empty(), "an accepted send or retry consumes its prepared batch");
        assert!(notes::take_left(&notes::notes_dir(&ws.inbox_dir()), true).is_empty(), "an accepted send or retry cannot replay after restarting");
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1);
    }
}

#[test]
fn local_acceptance_and_durable_receipts_share_the_copy_reservation() {
    struct Accepted {
        identity: craft_anything_engine::workspace::ProjectIdentity,
        dir: PathBuf,
        broken_receipt: Option<u64>,
        sends: usize,
    }
    impl Conversation for Accepted {
        fn send(&mut self, text: &str) {
            self.try_send(text).unwrap();
        }
        fn try_send(&mut self, _: &str) -> Result<(), ToolError> {
            self.sends += 1;
            assert_eq!(self.sends, 1, "receipt failures cannot start a fresh conversation for an accepted prompt");
            assert_eq!(self.identity.reserve_exclusive().expect_err("acceptance must still own the project reservation").code, ErrorCode::TimedOut);
            if let Some(id) = self.broken_receipt {
                std::fs::create_dir(self.dir.join(format!("{id}.read.json"))).unwrap();
            }
            Ok(())
        }
        fn session_lost(&self) -> bool {
            self.broken_receipt.is_some()
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            let _copy = self.identity.reserve_exclusive().unwrap();
            assert!(notes::recover(&self.dir, &[]).is_err(), "the first copy after acceptance cannot recover an accepted prompt before its outcome is known");
            vec![AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            }]
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }

    for damaged in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Acceptance", "Build it", TargetRef::None).unwrap();
        let run = bare_run(&ws);
        let first = run.add_note("The first request".into(), "First".into(), Vec::new());
        run.add_note("The second request".into(), "Second".into(), Vec::new());
        let mut worker = notes_worker(&ws, &run);
        let (tx, events) = std::sync::mpsc::channel();
        worker.tx = tx;
        let added = worker.added(&mut ws, false, true).unwrap().unwrap();
        let note_dir = notes::notes_dir(&ws.inbox_dir());
        let mut agent = Accepted { identity: ws.identity().unwrap().clone(), dir: note_dir.clone(), broken_receipt: damaged.then_some(first), sends: 0 };
        let result = worker.turn_with_wait(&mut ws, &mut agent, &added.prompt, false, Some("Fresh context".into()), |_, _| panic!("no retry is due"));
        if damaged {
            assert!(result.is_err(), "the actual receipt error remains visible");
        } else {
            result.unwrap();
        }
        assert_eq!(agent.sends, 1);
        assert!(worker.accepted_in_turn, "acceptance survives a later receipt error");
        drop(added);
        assert!(run.try_take_notes().unwrap().is_empty(), "accepted notes cannot return to the unaccepted queue");
        assert!(run.waiting().is_empty());
        let recovery = notes::recover(&note_dir, &[]);
        if damaged {
            assert!(recovery.is_err(), "one failed receipt must not leave this or later accepted notes automatically recoverable");
            assert!(note_dir.join(format!("{first}.sending.json")).is_file());
        } else {
            let recovery = recovery.unwrap();
            assert!(recovery.waiting.is_empty() && recovery.read.is_empty(), "a completed accepted prompt is consumed");
        }
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 2);
    }
}

#[test]
fn prepared_notes_survive_progress_failure_and_next_turn_cancellation() {
    use crate::agent::tests::{Scripted, turn};
    use crate::agent::{ApiConversation, EngineHost, LoopConfig, ModelSlot};
    use crate::model::{Block, ChatModel, Delta, Stop, StopReason, TurnRequest, TurnResult};
    use craft_anything_engine::workspace::progress::BUILD_PROGRESS_FILE;

    struct NoteDuringTurn {
        script: Scripted,
        notes: Arc<Mutex<Vec<Note>>>,
        inbox: Inbox,
    }
    impl ChatModel for NoteDuringTurn {
        fn turn(&mut self, request: &TurnRequest<'_>, delta: &mut dyn FnMut(Delta), stop: &Stop) -> Result<TurnResult, ToolError> {
            let note = Note {
                id: 901,
                text: "The pending follow-up".into(),
                shown: "The pending follow-up".into(),
                pictures: Vec::new(),
                questions: Vec::new(),
                added: std::time::SystemTime::now(),
            };
            self.inbox.with_reservation(|inbox| notes::hand_over(&notes::notes_dir(inbox), note.id, &note.text, Some(&notes::Carried::from(&note).note)))?;
            self.notes.lock().unwrap().push(note);
            self.script.turn(request, delta, stop)
        }
        fn model(&self) -> String {
            self.script.model()
        }
    }

    struct FailAfterPreparation {
        stop: Option<CancelToken>,
    }
    impl TargetKind for FailAfterPreparation {
        fn id(&self) -> &'static str {
            "prepared-note-fixture"
        }
        fn words(&self) -> KindWords {
            kind("app").words()
        }
        fn detect(&self, _: &DetectCx) -> Option<u32> {
            Some(u32::MAX)
        }
        fn default_stack(&self, _: &DetectCx) -> &'static str {
            "Rust (console)"
        }
        fn goal(&self) -> &'static str {
            "an app"
        }
        fn checks(&self, _: &Workspace) -> Vec<Box<dyn Check>> {
            Vec::new()
        }
        fn record_requests(&self, ws: &mut Workspace, requests: &[&str]) -> Result<(), ToolError> {
            if requests.contains(&"The pending follow-up") {
                if let Some(stop) = &self.stop {
                    stop.cancel();
                } else {
                    let path = ws.root.join(BUILD_PROGRESS_FILE);
                    std::fs::remove_file(&path).unwrap();
                    std::fs::create_dir(&path).unwrap();
                }
            }
            Ok(())
        }
    }

    for cancelled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Prepared notes", "Build an app", TargetRef::None).unwrap();
        std::fs::create_dir_all(ws.capture_dir()).unwrap();
        ws.manifest.stack = "Rust (console)".into();
        ws.save().unwrap();
        let mut worker = check_worker(&ws, false);
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tx = tx;
        let seen = Arc::default();
        let model = NoteDuringTurn {
            script: Scripted {
                turns: [turn(vec![Block::Text { text: "Completed the first request".into() }], StopReason::EndTurn)].into(),
                seen: Arc::clone(&seen),
            },
            notes: worker.notes.clone(),
            inbox: worker.inbox.clone(),
        };
        let slot = ModelSlot {
            name: "Scripted".into(),
            model: Box::new(model),
            local: true,
            effort: None,
            max_turns: 10,
            context_tokens: 0,
            tools: Default::default(),
        };
        let api = ApiConversation::start(Arc::new(EngineHost(worker.engine.clone())), vec![slot], LoopConfig::default()).unwrap();
        let entry = crate::BackendEntry {
            config: crate::BackendConfig {
                name: "Scripted".into(),
                kind: BackendKind::OpenaiCompatible,
                model: "scripted".into(),
                base_url: None,
                ssh_host: None,
                enabled: true,
            },
            options: Default::default(),
        };
        let mut opts = RunOptions { message: Some("Build the first request".into()), ..RunOptions::default() };
        opts.kinds.register(Arc::new(FailAfterPreparation { stop: cancelled.then(|| worker.stop.clone()) }));
        let error = worker.run(&mut ws, entry, Some(api), None, super::super::KeptHistory::default(), &opts).unwrap_err();
        assert_eq!(seen.lock().unwrap().len(), 1, "the prepared follow-up has not reached a second model turn");
        if cancelled {
            assert_eq!(error.code, ErrorCode::Cancelled);
        } else {
            assert!(error.message.contains("build-progress.json"), "the actual progress-write error is retained: {error:?}");
        }
        assert_eq!(
            worker.notes.lock().unwrap().iter().map(|note| note.text.as_str()).collect::<Vec<_>>(),
            ["The pending follow-up"],
            "pre-send failures must restore the prepared request"
        );
        assert!(!rx.try_iter().any(|event| matches!(event, RunEvent::Note { .. })), "a pre-send failure cannot publish a delivered-note event");
        let expected = notes::Carried::from(&worker.notes.lock().unwrap()[0]).note;
        assert_eq!(notes::take_left(&notes::notes_dir(&ws.inbox_dir()), true), [expected], "the originally durable request also survives closing the app");
    }
}

#[test]
fn hook_claimed_notes_never_enter_a_prompt_after_any_busy_relay_stage() {
    for stage in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = Workspace::create(dir.path(), "Claimed notes", "Build it", TargetRef::None).unwrap();
        let mut run = bare_run(&ws);
        let id = run.add_note("Already delivered by the hook".into(), "Already delivered".into(), Vec::new());
        let notes_dir = notes::notes_dir(&ws.inbox_dir());
        assert_eq!(notes::claim(&notes_dir).len(), 1);
        let mut worker = notes_worker(&ws, &run);
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tx = tx;
        let copy = (stage == 0).then(|| ws.identity().unwrap().reserve_exclusive().unwrap());
        let kind = Arc::new(CopyDuringNoteRelay { first: AtomicBool::new(true), in_request: stage == 1, held: Mutex::new(None) });
        if stage != 0 {
            worker.self_check = Some((kind.clone(), 1.0));
        }
        worker.relay_read_notes(&mut ws).unwrap();
        run.running.store(false, Ordering::SeqCst);
        assert!(run.take_notes().is_empty(), "finished-run handoff cannot resend a hook-claimed note");
        assert!(run.waiting().is_empty(), "the busy relay separates delivered notes from unsent requests");
        assert_eq!(worker.pending_read.len(), 1, "the busy relay leaves its acknowledgement pending");
        if stage == 0 {
            worker.emit(RunEvent::Finished { ok: true, message: "Finished while copying".into(), paused: false });
            drop(worker);
            assert_eq!(
                run.feed_now().iter().filter(|item| matches!(item, feed::FeedItem::User(user) if user.text() == "Already delivered")).count(),
                1,
                "a hook-delivered note must remain in the finished feed while acknowledgement is busy"
            );
            assert!(run.take_notes().is_empty(), "worker exit cannot return a delivered note to the next run");
            assert_eq!(rx.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1);
            continue;
        }
        assert!(worker.added(&mut ws, true, true).unwrap().is_none(), "a busy acknowledgement cannot turn a hook-claimed note into a prompt");
        assert_eq!(worker.pending_read.len(), 1, "a busy acknowledgement preserves its pending note");
        assert!(notes::was_read(&notes_dir, id), "a busy acknowledgement must preserve the hook's claim marker");
        drop(copy);
        drop(kind.held.lock().unwrap().take());
        assert!(worker.added(&mut ws, true, true).unwrap().is_none(), "a hook-claimed note must never re-enter the next prompt after a busy relay");
        assert!(worker.pending_read.is_empty(), "the final no-prompt check acknowledges the delivered note after the reservation is released");
        assert!(!notes::was_read(&notes_dir, id), "a completed acknowledgement clears the hook's claim marker");
        assert_eq!(rx.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1, "delivery is published before acknowledgement succeeds");
        worker.relay_read_notes(&mut ws).unwrap();
        assert!(run.waiting().is_empty());
        assert!(!notes::was_read(&notes_dir, id));
        assert_eq!(worker.taken_in_turn.len(), 1);
        worker.relay_read_notes(&mut ws).unwrap();
        assert_eq!(rx.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 0, "retrying acknowledgement cannot publish delivery again");
        assert_eq!(
            run.feed_now().iter().filter(|item| matches!(item, feed::FeedItem::User(user) if user.text() == "Already delivered")).count(),
            1,
            "acknowledgement retries keep exactly one delivered note in the feed"
        );
    }
}

#[test]
fn extraction_directory_creation_keeps_the_original_project_identity() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::create(dir.path(), "Original", "Build it", TargetRef::None).unwrap();
    ws.clone().delete().unwrap();
    assert_eq!(create_original_dir(&ws).expect_err("extraction must not recreate a deleted project").code, ErrorCode::NotFound);
    assert!(!ws.app_dir().exists(), "deletion's terminal reservation must not grow new payload");
    let replacement = Workspace::create_at(&ws.root, "Replacement", "Keep it", TargetRef::None, None).unwrap();
    assert_eq!(create_original_dir(&ws).expect_err("extraction must reject a replacement project").code, ErrorCode::FileChanged);
    assert!(!replacement.app_dir().exists());
    create_original_dir(&replacement).unwrap();
    assert!(replacement.app_dir().join("Original").is_dir(), "a current owner can prepare extraction");
}

#[test]
fn finished_note_handoff_keeps_ownership_and_explicit_lost_conversation_returns() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::create(dir.path(), "Finished notes", "Build it", TargetRef::None).unwrap();
    let run = bare_run(&ws);
    let claimed = run.add_note("The hook already got this".into(), "Read request".into(), Vec::new());
    let notes_dir = notes::notes_dir(&ws.inbox_dir());
    assert_eq!(notes::claim(&notes_dir).len(), 1);
    let mut worker = notes_worker(&ws, &run);
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    worker.relay_read_notes(&mut ws).unwrap();
    assert_eq!(worker.pending_read.len(), 1);
    run.running.store(false, Ordering::SeqCst);
    assert!(run.take_notes().is_empty(), "a finished run cannot hand a hook-delivered note to another run");
    assert!(notes::was_read(&notes_dir, claimed), "the busy acknowledgement has not removed the marker");
    let error = worker.give_back_taken(&ws, ToolError::new(ErrorCode::ProgramFailed, "The conversation was lost"));
    assert_eq!(error.message, "The conversation was lost");
    assert!(worker.pending_read.is_empty(), "returned notes are no longer pending delivery acknowledgement");
    let returned = run.take_notes();
    assert_eq!(returned.iter().map(|note| note.id).collect::<Vec<_>>(), [claimed], "explicit lost-conversation returns override their old read markers");
    assert!(run.returned_notes.lock().unwrap().is_empty(), "successful handoff releases the returned IDs");
    drop(copy);

    // A hook may finish after the last relay. Finished-run handoff checks that claim too,
    // without taking a write reservation from an unrelated source copy.
    let late = run.add_note("Claimed after the last relay".into(), "Late claim".into(), Vec::new());
    assert_eq!(notes::claim(&notes_dir).len(), 1);
    let unread = run.add_note("Still waiting".into(), "Still waiting".into(), Vec::new());
    let copy = ws.identity().unwrap().reserve_exclusive().unwrap();
    let left = run.take_notes();
    assert_eq!(left.iter().map(|note| note.id).collect::<Vec<_>>(), [unread], "a late read marker cannot become the next prompt");
    assert!(notes::was_read(&notes_dir, late));
    drop(copy);

    // Prompt-delivered notes belong to the same turn as hook-delivered notes: a backend
    // explicitly losing that conversation must return both kinds, even after send returned.
    struct Lost {
        sent: Vec<String>,
        empty_first: bool,
    }
    impl Conversation for Lost {
        fn send(&mut self, text: &str) {
            self.sent.push(text.into());
        }
        fn session_lost(&self) -> bool {
            !self.last_turn_empty()
        }
        fn last_turn_empty(&self) -> bool {
            self.empty_first && self.sent.len() == 1
        }
        fn poll(&mut self) -> Vec<AgentEvent> {
            let mut events = Vec::new();
            if !self.last_turn_empty() {
                events.push(AgentEvent::Error { message: "The prepared conversation was lost".into(), remediation: None, log: None });
            }
            events.push(AgentEvent::TurnDone {
                backend: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                tokens_unknown: false,
                cost_usd: None,
                cost_is_estimate: false,
            });
            events
        }
        fn answer_consent(&mut self, _: &str, _: bool) {}
        fn stop(&mut self) {}
        fn is_busy(&self) -> bool {
            false
        }
    }
    std::fs::create_dir_all(ws.app_dir()).unwrap();
    for (empty_first, resend) in [(false, false), (true, false), (false, true)] {
        let prompt_note = run.add_note("Recover the accepted prompt".into(), "Recover the prompt".into(), Vec::new());
        let added = worker.added(&mut ws, true, true).unwrap().unwrap();
        let (sent, events) = std::sync::mpsc::channel();
        worker.tx = sent;
        let mut lost = Lost { sent: Vec::new(), empty_first };
        let error = worker.builder_turn(&mut ws, &mut lost, &added.prompt, true, None, &mut AppFingerprintCache::default()).unwrap_err();
        assert_eq!(error.message, "The prepared conversation was lost");
        assert_eq!(lost.sent.len(), 1 + usize::from(empty_first), "an empty turn retries the same builder invocation exactly once");
        assert!(lost.sent.iter().all(|sent| sent == &added.prompt));
        drop(added);
        if resend {
            assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [prompt_note]);
            assert!(run.returned_notes.lock().unwrap().contains(&prompt_note));
            let again = worker.added(&mut ws, true, true).unwrap().unwrap();
            deliver_added(&mut worker, &mut ws, &again);
            drop(again);
            assert!(run.take_notes().is_empty(), "an accepted resend consumes the returned note");
        } else {
            assert_eq!(
                run.take_notes().iter().map(|note| note.id).collect::<Vec<_>>(),
                [prompt_note],
                "a lost conversation returns its accepted prompt notes, including after an empty-turn retry"
            );
        }
        assert_eq!(events.try_iter().filter(|event| matches!(event, RunEvent::Note { .. })).count(), 1, "returning a note cannot publish a duplicate delivery");
        assert!(run.returned_notes.lock().unwrap().is_empty());
    }

    // An invalid marker is an error, not proof that the builder received anything. The same
    // retained run can hand its queue over once the bad record is removed.
    let malformed = run.add_note("Keep this undecided request".into(), "Undecided".into(), Vec::new());
    std::fs::create_dir(notes_dir.join(format!("{malformed}.read.json"))).unwrap();
    assert!(run.take_notes().is_empty());
    assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [malformed], "failed claim classification must preserve the entire queue");
    std::fs::remove_dir(notes_dir.join(format!("{malformed}.read.json"))).unwrap();
    assert_eq!(run.take_notes().iter().map(|note| note.id).collect::<Vec<_>>(), [malformed]);

    let stale = run.add_note("Keep the original owner's request".into(), "Original owner".into(), Vec::new());
    ws.clone().delete().unwrap();
    let replacement = Workspace::create_at(&ws.root, "Replacement", "Keep it", TargetRef::None, None).unwrap();
    assert!(run.take_notes().is_empty());
    assert_eq!(run.waiting().iter().map(|note| note.id).collect::<Vec<_>>(), [stale], "failed identity checks must not consume the old queue");
    assert!(!notes::notes_dir(&replacement.inbox_dir()).exists());
}
