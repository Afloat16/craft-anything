use super::*;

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
    let evidence = |number| {
        EvidenceBuilder::new("fixture", Subject::default(), Environment::builtin(true)).result(json!({"number": number})).build().unwrap()
    };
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
        backend: "fixture".into(), input_tokens: 17, output_tokens: 9, tokens_unknown: true, cost_usd: Some(0.5), cost_is_estimate: false,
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
        backend: "fixture".into(), input_tokens: 17, output_tokens: 9, tokens_unknown: false, cost_usd: Some(0.5), cost_is_estimate: false,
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
    assert_eq!(worker.notes.lock().unwrap().len(), before);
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
    fn id(&self) -> &'static str { "fixture" }
    fn words(&self) -> KindWords { kind("website").words() }
    fn detect(&self, _cx: &DetectCx) -> Option<u32> { None }
    fn default_stack(&self, _cx: &DetectCx) -> &'static str { "fixture" }
    fn goal(&self) -> &'static str { "fixture" }
    fn checks(&self, _ws: &Workspace) -> Vec<Box<dyn Check>> { Vec::new() }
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
        assert_eq!(worker.notes.lock().unwrap().len(), 2, "a busy stage keeps both notes pending");
        assert!(worker.taken_in_turn.is_empty(), "pending notes have not been acknowledged");
        drop(kind.held.lock().unwrap().take());
        worker.relay_read_notes(&mut ws).unwrap();
        assert!(worker.notes.lock().unwrap().is_empty());
        assert_eq!(worker.taken_in_turn.len(), 2);
        worker.relay_read_notes(&mut ws).unwrap();
        assert_eq!(worker.taken_in_turn.len(), 2, "retrying does not replay acknowledged notes");
    }
}
