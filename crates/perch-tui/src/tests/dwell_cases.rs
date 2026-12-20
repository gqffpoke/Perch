//! Exercise the owner state without sleeping or racing a real scheduler.
use super::*;

fn dispatch(ui: &mut Ui, at: Instant) -> Job {
    ui.schedule_dwell(at, || Ok(false)).unwrap();
    let job = ui.pending.pop_front().expect("one due request");
    assert!(matches!(job.req, Request::AutoMarkRead { .. }));
    assert!(ui.pending.is_empty());
    job
}

fn refresh_page(ui: &mut Ui, page: Page) {
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    finish(ui, Response::List(page));
}

fn no_timer(ui: &mut Ui) {
    ui.schedule_dwell(Instant::now() + Duration::from_secs(600), || {
        panic!("an ineligible selection must not even check for input")
    })
    .unwrap();
    assert!(
        !ui.pending
            .iter()
            .any(|j| matches!(j.req, Request::AutoMarkRead { .. }))
    );
}

fn pointer(ui: &mut Ui, kind: MouseEventKind, index: u16) {
    let place = ui.view.geo.articles;
    ui.mouse(MouseEvent {
        kind,
        column: place.x + 2,
        row: place.y + index + 1,
        modifiers: KeyModifiers::NONE,
    });
}

#[test]
fn pointer_click_cancels_shortcut_and_selects_but_hover_keeps_it() {
    let mut ui = fixture();
    paint(&mut ui, 120, 40);
    chars(&mut ui, "a");
    pointer(&mut ui, MouseEventKind::Moved, 2);
    assert_eq!(ui.prefix, "a");
    pointer(&mut ui, MouseEventKind::Down(MouseButton::Left), 2);
    assert!(ui.prefix.is_empty());
    assert_eq!(ui.index, 2);
}

#[test]
fn prefix_cancels_dwell_until_reselection() {
    let mut ui = fixture();
    ui.page.snapshot = Some(77);
    chars(&mut ui, "j");
    assert!(ui.dwell_deadline().is_some());
    chars(&mut ui, "a");
    assert!(!ui.prefix.is_empty());
    no_timer(&mut ui);
    ui.key(KeyCode::Esc.into());
    no_timer(&mut ui);
    chars(&mut ui, "j");
    assert!(ui.dwell_deadline().is_some());
}

#[test]
fn exactly_once_at_deadline_without_input_or_speculative_read() {
    let mut ui = fixture();
    assert_eq!(
        ui.options.auto_mark_read_delay,
        Some(Duration::from_secs(3))
    );
    ui.options.auto_mark_read_epoch = 42;
    ui.page.snapshot = Some(77);
    ui.page.rows[1].read_epoch = 9;
    ui.page.rows[1].tags = vec!["keep".into()];
    ui.page.rows[1].starred = true;
    ui.page.rows[1].read_later = true;
    no_timer(&mut ui);
    let before = Instant::now();
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    assert!(due >= before + Duration::from_secs(3));
    assert!(due <= Instant::now() + Duration::from_secs(3));
    ui.preview_at = None;
    ui.last_poll = due - Duration::from_millis(100);
    assert_eq!(
        next_wait(&ui, due - Duration::from_millis(3)),
        Duration::from_millis(3)
    );
    ui.schedule_dwell(due - Duration::from_nanos(1), || panic!("not due"))
        .unwrap();
    assert!(ui.pending.is_empty());
    let job = dispatch(&mut ui, due);
    assert!(matches!(
        job.req,
        Request::AutoMarkRead {
            id: 2,
            read_epoch: 9,
            policy_epoch: 42,
            delay_ms: 3000,
            ..
        }
    ));
    no_timer(&mut ui);
    assert!(!ui.current().unwrap().read);
    assert_eq!(ui.page.unread, 12);
    let mut fresh = ui.page.clone();
    fresh.rows[1].read = true;
    fresh.rows[1].read_epoch = 10;
    fresh.rows.retain(|r| r.id == 2);
    fresh.sources[0].unread = 11;
    fresh.unread = 11;
    ui.accept(work(job, Ok(Response::AutoRead(Some(fresh)))));
    let current = ui.current().unwrap();
    assert!(current.read && current.starred && current.read_later && current.unconfirmed);
    assert_eq!(current.tags, ["keep"]);
    assert_eq!(
        (
            ui.index,
            ui.page.snapshot,
            ui.page.unread,
            ui.tree[0].unread
        ),
        (1, Some(77), 11, 11)
    );
    assert!(!ui.page.rows[2].read);
    assert!(
        ui.pending.is_empty(),
        "exact reply must not queue a second read"
    );
    assert_eq!(ui.page.rows.len(), 12);
    assert_eq!(ui.current().unwrap().id, 2);
    assert_eq!(ui.current().unwrap().read_epoch, 10);
    assert_eq!(
        ui.tree.iter().find(|s| s.feed == Some(7)).unwrap().unread,
        11
    );
    no_timer(&mut ui);
}

#[test]
fn deliberate_moves_only_and_never_accumulate_old_time() {
    let mut ui = fixture();
    let start = Instant::now();
    ui.select_for_dwell(start);
    let old = ui.dwell_deadline().unwrap();
    ui.index = 1;
    ui.select_for_dwell(start + Duration::from_secs(2));
    ui.index = 0;
    ui.select_for_dwell(start + Duration::from_millis(2500));
    ui.schedule_dwell(old, || panic!("old A deadline")).unwrap();
    assert_eq!(
        ui.dwell_deadline(),
        Some(start + Duration::from_millis(5500))
    );
    let due = ui.dwell_deadline().unwrap();
    ui.schedule_dwell(due, || Ok(true)).unwrap();
    assert!(ui.pending.is_empty(), "input already waiting must win");
    chars(&mut ui, "jkj");
    let next = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, next);
    assert!(matches!(job.req, Request::AutoMarkRead { id: 2, .. }));
    chars(&mut ui, "kj");
    let Request::AutoMarkRead { cancel, .. } = &job.req else {
        unreachable!()
    };
    assert!(cancel.load(Ordering::Acquire));
    let new_due = ui.dwell_deadline().unwrap();
    ui.accept(work(job, Ok(Response::Idle)));
    assert_eq!(ui.dwell_deadline(), Some(new_due));
    assert!(!ui.current().unwrap().read);
}

#[test]
fn manual_unread_and_history_do_not_rearm_the_current_selection() {
    let mut ui = fixture();
    ui.page.snapshot = Some(23);
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, due);
    let mut page = ui.page.clone();
    page.rows[1].read = true;
    page.rows[1].read_epoch = 1;
    ui.accept(work(job, Ok(Response::AutoRead(Some(page)))));
    chars(&mut ui, "m");
    assert!(
        matches!(&ui.pending[0].req, Request::Action {name, ids, ..} if name == "unread" && ids == &[2])
    );
    finish(&mut ui, Response::Message("Saved".into()));
    assert!(!ui.current().unwrap().read);
    let mut page = ui.page.clone();
    page.rows[1].read_epoch = 2;
    finish(&mut ui, Response::List(page));
    ui.select_for_dwell(Instant::now());
    no_timer(&mut ui);
    chars(&mut ui, "kj");
    let due = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, due);
    assert!(matches!(
        job.req,
        Request::AutoMarkRead {
            id: 2,
            read_epoch: 2,
            ..
        }
    ));
    chars(&mut ui, "u");
    assert!(
        matches!(&job.req, Request::AutoMarkRead { cancel, .. } if cancel.load(Ordering::Acquire))
    );
    ui.accept(work(job, Ok(Response::Idle)));
    finish(&mut ui, Response::Changed);
    let page = ui.page.clone();
    finish(&mut ui, Response::List(page));
    no_timer(&mut ui);
    ui.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    finish(&mut ui, Response::Changed);
    let page = ui.page.clone();
    finish(&mut ui, Response::List(page));
    no_timer(&mut ui);
}

#[test]
fn supported_modal_focus_and_safety_transitions_cancel_before_writer_commit() {
    for action in [
        "read",
        "unread_article",
        "hide",
        "open",
        "reader",
        "visual",
        "select",
        "help",
        "delete",
        "command",
        "search",
        "filter",
        "preview",
        "feeds",
        "reload_list",
        "starred",
        "undo",
        "redo",
        "list_unread",
        "quit",
    ] {
        let mut ui = fixture();
        ui.page.snapshot = Some(12);
        chars(&mut ui, "j");
        let due = ui.dwell_deadline().unwrap();
        let job = dispatch(&mut ui, due);
        ui.invoke(action);
        ui.reconcile_dwell();
        assert!(
            matches!(&job.req, Request::AutoMarkRead { cancel, .. } if cancel.load(Ordering::Acquire)),
            "{action}"
        );
        ui.accept(work(job, Ok(Response::Idle)));
        assert!(!ui.current().unwrap().read, "{action}");
        no_timer(&mut ui);
    }
    for transition in ["lost", "read-only", "recovery", "privacy", "settings"] {
        let mut ui = fixture();
        chars(&mut ui, "j");
        let due = ui.dwell_deadline().unwrap();
        let job = dispatch(&mut ui, due);
        match transition {
            "lost" => {
                apply_event(&mut ui, Event::FocusLost, None);
                chars(&mut ui, "j");
                apply_event(&mut ui, Event::FocusGained, None);
            }
            "read-only" => ui.options.read_only = true,
            "recovery" => ui.options.recovery = Some("diagnostic".into()),
            "privacy" => ui.observe_privacy_epoch(1),
            "settings" => {
                ui.invoke("settings");
                finish(
                    &mut ui,
                    Response::Panel {
                        title: "Settings".into(),
                        lines: vec![],
                    },
                );
            }
            _ => unreachable!(),
        }
        ui.reconcile_dwell();
        assert!(
            matches!(&job.req, Request::AutoMarkRead { cancel, .. } if cancel.load(Ordering::Acquire)),
            "{transition}"
        );
        assert!(!ui.dwell.active());
        no_timer(&mut ui);
    }
}

#[test]
fn hot_reload_restarts_only_the_effective_policy_and_revokes_a_delayed_writer() {
    let mut ui = fixture();
    chars(&mut ui, "j");
    let original = ui.dwell_deadline().unwrap();
    let mut opts = ui.options.clone();
    opts.config["ui"]["status"] = false.into();
    ui.accept(work(Job::default(), Ok(Response::Options(opts.clone()))));
    assert_eq!(ui.dwell_deadline(), Some(original));
    ui.accept(work(
        Job::default(),
        Ok(Response::Message("Invalid settings".into())),
    ));
    assert_eq!(ui.dwell_deadline(), Some(original));
    let job = dispatch(&mut ui, original);
    opts.auto_mark_read_epoch += 1;
    opts.auto_mark_read_delay = None;
    ui.accept(work(Job::default(), Ok(Response::Options(opts.clone()))));
    assert!(
        matches!(&job.req, Request::AutoMarkRead { cancel, .. } if cancel.load(Ordering::Acquire))
    );
    no_timer(&mut ui);
    for delay in [10_000, 1000, 500] {
        let start = Instant::now();
        opts.auto_mark_read_delay = Some(Duration::from_millis(delay));
        opts.auto_mark_read_epoch += 1;
        ui.accept(work(Job::default(), Ok(Response::Options(opts.clone()))));
        let due = ui.dwell_deadline().unwrap();
        assert!(due >= start + Duration::from_millis(delay));
        assert!(due <= Instant::now() + Duration::from_millis(delay));
    }
    let due = ui.dwell_deadline().unwrap();
    ui.accept(work(job, Ok(Response::Idle)));
    let short = dispatch(&mut ui, due);
    assert!(matches!(
        short.req,
        Request::AutoMarkRead {
            delay_ms: 500,
            policy_epoch: 4,
            ..
        }
    ));
    ui.accept(work(short, Err("Disk protected".into())));
    assert!(
        ui.note
            .as_ref()
            .is_some_and(|(message, _, error)| *error && message == "Disk protected")
    );
    assert!(!ui.current().unwrap().read);
    no_timer(&mut ui);
    ui.select_for_dwell(Instant::now());
    no_timer(&mut ui);
}

#[test]
fn metadata_and_view_updates_keep_the_deadline_but_changed_identity_cancels() {
    for transition in ["epoch", "hidden", "read", "deleted", "representative"] {
        let mut ui = fixture();
        ui.page.snapshot = Some(2);
        chars(&mut ui, "j");
        let due = ui.dwell_deadline().unwrap();
        apply_event(&mut ui, Event::Resize(80, 20), None);
        // Exercise layout changes independently of entering a shortcut prefix.
        ui.invoke("preview_toggle");
        assert!(!ui.view.preview);
        ui.accept(work(
            Job {
                req: Request::Article(2),
                serial: ui.preview_serial,
                ..Default::default()
            },
            Ok(Response::Article(article(2))),
        ));
        let mut page = ui.page.clone();
        page.rows[1].title = "New title only".into();
        page.rows[1].tags.push("custom".into());
        page.rows[1].starred = true;
        page.rows[1].read_later = true;
        page.rows[2].read_epoch += 1;
        page.unread = 9;
        refresh_page(&mut ui, page.clone());
        assert_eq!(ui.dwell_deadline(), Some(due));
        match transition {
            "epoch" => page.rows[1].read_epoch += 1,
            "hidden" => page.rows[1].hidden = true,
            "read" => page.rows[1].read = true,
            "deleted" => page.rows[1].removed = true,
            "representative" => {
                page.rows[1].feed_id += 1;
                page.rows[1].read_epoch += 1;
            }
            _ => unreachable!(),
        }
        refresh_page(&mut ui, page);
        no_timer(&mut ui);
        assert_eq!(ui.index, 1);
    }
}

#[test]
fn pointer_and_keyboard_moves_select_but_hover_and_implicit_selection_never_arm() {
    let mut ui = fixture();
    paint(&mut ui, 120, 40);
    pointer(&mut ui, MouseEventKind::Moved, 2);
    no_timer(&mut ui);
    pointer(&mut ui, MouseEventKind::Down(MouseButton::Left), 0);
    let first = ui.dwell_deadline().unwrap();
    pointer(&mut ui, MouseEventKind::Moved, 2);
    assert_eq!(ui.dwell_deadline(), Some(first));
    pointer(&mut ui, MouseEventKind::Down(MouseButton::Left), 1);
    assert_eq!(ui.current().unwrap().id, 2);
    assert!(ui.dwell_deadline().is_some());
    pointer(&mut ui, MouseEventKind::ScrollDown, 1);
    assert_eq!(ui.current().unwrap().id, 3);
    let due = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, due);
    assert!(matches!(job.req, Request::AutoMarkRead { id: 3, .. }));
    ui.accept(work(job, Ok(Response::Idle)));
    for key in [
        KeyCode::Home,
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ] {
        let old = ui.current().unwrap().id;
        ui.key(KeyEvent::from(key));
        assert_ne!(ui.current().unwrap().id, old);
        assert!(ui.dwell_deadline().is_some(), "{key:?}");
    }
    for movement in ["gg", "}", "n", "N", "G", "{", "k", "j"] {
        let old = ui.current().unwrap().id;
        chars(&mut ui, movement);
        assert_ne!(ui.current().unwrap().id, old, "{movement}");
        assert!(ui.dwell_deadline().is_some(), "{movement}");
    }
    let mut restored = fixture();
    restored.restore_id = Some(4);
    restored.initial_list();
    let page = restored.page.clone();
    finish(&mut restored, Response::List(page));
    assert_eq!(restored.current().unwrap().id, 4);
    no_timer(&mut restored);
    restored.scope(1);
    let page = restored.page.clone();
    finish(&mut restored, Response::List(page));
    no_timer(&mut restored);
}

#[test]
fn no_timer_while_read_only_disabled_hidden_or_on_already_read_rows() {
    for state in ["read_only", "disabled", "hidden", "removed", "read"] {
        let mut ui = fixture();
        match state {
            "read_only" => ui.options.read_only = true,
            "disabled" => ui.options.auto_mark_read_delay = None,
            "hidden" => ui.page.rows[1].hidden = true,
            "removed" => ui.page.rows[1].removed = true,
            "read" => ui.page.rows[1].read = true,
            _ => unreachable!(),
        }
        chars(&mut ui, "j");
        no_timer(&mut ui);
    }
}

#[test]
fn progressive_count_preserves_intent_and_deferred_paging_waits_for_visible_destination() {
    let mut ui = fixture();
    initial_prefix(&mut ui, 101, (1..=150).map(row).collect());
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 101,
            total: 200,
        }),
    ));
    assert_eq!(ui.dwell_deadline(), Some(due));
    initial_prefix(&mut ui, 102, (1..=150).map(row).collect());
    ui.index = 148;
    chars(&mut ui, "jj");
    no_timer(&mut ui);
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 102,
            total: 151,
        }),
    ));
    no_timer(&mut ui);
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(151)],
            snapshot: Some(102),
            total: Some(151),
            ..Default::default()
        }),
    );
    let at = ui.dwell_deadline().unwrap();
    let sent = dispatch(&mut ui, at);
    assert!(matches!(sent.req, Request::AutoMarkRead { id: 151, .. }));
}

#[test]
fn thousand_virtual_cancellations_keep_one_intent_and_no_pending_jobs() {
    let mut ui = fixture();
    for _ in 0..500 {
        chars(&mut ui, "jk");
        assert!(ui.pending.is_empty());
    }
    let due = ui.dwell_deadline().unwrap();
    ui.busy = Some(Instant::now());
    no_timer(&mut ui);
    ui.busy = None;
    let job = dispatch(&mut ui, due);
    assert!(matches!(job.req, Request::AutoMarkRead { id: 1, .. }));
    ui.scope(1);
    assert!(
        matches!(&job.req, Request::AutoMarkRead { cancel, .. } if cancel.load(Ordering::Acquire))
    );
    let page = ui.page.clone();
    finish(&mut ui, Response::List(page));
    ui.accept(work(job, Ok(Response::AutoRead(None))));
    assert!(ui.pending.is_empty());
    assert!(!ui.current().unwrap().read);
    no_timer(&mut ui);
}

#[test]
fn suspension_and_clock_anomalies_veto_an_interval_but_cannot_advance_a_deadline() {
    let start = Instant::now();
    let wall = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(200);
    let wait = || dwell::Wait::new(start, wall, Duration::from_millis(100));
    let ms = Duration::from_millis;
    assert!(!wait().interrupted(start + ms(100), wall + ms(100)));
    assert!(!wait().interrupted(start + ms(120), wall + ms(125)));
    // Windows-like monotonic overrun, Unix-like wall-only jump, then clock rollback.
    assert!(wait().interrupted(start + ms(8000), wall + ms(8000)));
    assert!(wait().interrupted(start + ms(100), wall + ms(8000)));
    assert!(wait().interrupted(start + ms(100), wall - ms(1)));
    assert!(dwell::Wait::new(start + ms(1), wall, ms(100)).interrupted(start, wall));
}

#[test]
fn a_stall_in_the_initial_selection_batch_requires_fresh_input() {
    let ms = Duration::from_millis;
    let batch = Instant::now();
    let wall = std::time::SystemTime::UNIX_EPOCH + ms(1_000_000);
    for (instant_elapsed, wall_elapsed, interrupted) in
        [(10, 10, false), (8_000, 8_000, true), (10, 8_000, true)]
    {
        let mut ui = fixture();
        ui.options.auto_mark_read_delay = Some(ms(100));
        assert!(!ui.dwell.active());
        let batch_wait = dwell::Wait::new(batch, wall, Duration::ZERO);
        ui.select_for_dwell(batch + ms(1));
        assert!(ui.dwell.active());
        let resume = batch + ms(instant_elapsed);
        ui.dwell
            .observe_wait(Some(batch_wait), resume, wall + ms(wall_elapsed));
        ui.schedule_dwell(resume, || panic!("must not mark read on resume"))
            .unwrap();
        assert!(ui.pending.is_empty());
        assert!(!ui.current().unwrap().read);
        assert_eq!(!ui.dwell.active(), interrupted);
        if interrupted {
            no_timer(&mut ui);
            ui.index = 1;
            ui.select_for_dwell(resume);
            assert_eq!(ui.dwell_deadline(), Some(resume + ms(100)));
        } else {
            assert_eq!(ui.dwell_deadline(), Some(batch + ms(101)));
        }
    }
}

#[test]
fn rapid_return_before_manual_unread_epoch_refresh_does_not_trust_a_stale_row() {
    let mut ui = fixture();
    ui.page.snapshot = Some(41);
    ui.page.rows[1].read = true;
    ui.page.rows[1].read_epoch = 8;
    chars(&mut ui, "jm");
    finish(&mut ui, Response::Changed);
    let refresh = ui.pending.pop_front().unwrap();
    assert!(
        matches!(&refresh.req, Request::Action {name, ids, value, ..}
        if name == "refresh_rows" && ids == &[2] && value == "41")
    );
    chars(&mut ui, "kj");
    assert!(ui.dwell.active());
    let mut fresh = ui.page.clone();
    fresh.rows.retain(|r| r.id == 2);
    fresh.rows[0].read_epoch = 9;
    ui.accept(work(refresh, Ok(Response::List(fresh))));
    // An unexpected epoch could also be a new revision or a CLI mutation.
    no_timer(&mut ui);
    assert_eq!(ui.current().unwrap().id, 2);
    assert!(!ui.current().unwrap().read);
    chars(&mut ui, "kj");
    let due = ui.dwell_deadline().unwrap();
    assert!(matches!(
        dispatch(&mut ui, due).req,
        Request::AutoMarkRead {
            id: 2,
            read_epoch: 9,
            ..
        }
    ));
}

#[test]
fn disabled_policy_preserves_only_deliberate_selection_when_reenabled() {
    for deliberate in [false, true] {
        let mut ui = fixture();
        let opts = ui.options.clone();
        ui.options.auto_mark_read_delay = None;
        if deliberate {
            chars(&mut ui, "j");
        }
        no_timer(&mut ui);
        let at = Instant::now();
        ui.accept(work(Job::default(), Ok(Response::Options(opts))));
        if deliberate {
            assert!(ui.dwell_deadline().unwrap() >= at + Duration::from_secs(3));
        } else {
            no_timer(&mut ui);
        }
    }
}

#[test]
fn explicit_browser_result_beats_dwell_in_both_directions() {
    for succeeds in [false, true] {
        let mut ui = fixture();
        chars(&mut ui, "j");
        assert!(ui.dwell_deadline().is_some());
        ui.invoke("open");
        let action = ui.pending.pop_front().unwrap();
        assert!(
            matches!(&action.req,Request::Action{name, ids, ..} if name == "open" && ids == &[2])
        );
        let result = if succeeds {
            Ok(Response::Changed)
        } else {
            Err("Browser unavailable".into())
        };
        ui.accept(work(action, result));
        assert_eq!(ui.current().unwrap().read, succeeds);
        assert_eq!(ui.current().unwrap().unconfirmed, !succeeds);
        no_timer(&mut ui);
    }
}

#[test]
fn half_page_navigation_search_selection_and_cancelled_page_turn() {
    let mut ui = fixture();
    ui.filter = "title:example".into();
    ui.page.snapshot = Some(88);
    for c in ['d', 'u'] {
        let old = ui.current().unwrap().id;
        ui.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        assert_ne!(ui.current().unwrap().id, old);
        assert!(ui.dwell_deadline().is_some());
    }
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = Some(152);
    ui.index = 148;
    chars(&mut ui, "jj");
    assert!(ui.fetching_list && ui.dwell.active());
    let stale = ui.pending.pop_front().unwrap();
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(!ui.fetching_list && !ui.dwell.active());
    ui.accept(work(
        stale,
        Ok(Response::List(Page {
            rows: vec![row(151), row(152)],
            snapshot: Some(88),
            total: Some(152),
            ..Default::default()
        })),
    ));
    assert_eq!(ui.current().unwrap().id, 150);
    no_timer(&mut ui);
}

#[test]
fn committed_archived_only_story_keeps_the_authoritative_live_unread_count() {
    let mut ui = fixture();
    ui.page.snapshot = Some(2);
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, due);
    let mut snapshot = ui.page.clone();
    snapshot.rows[1].read = true;
    snapshot.rows[1].read_epoch = 1;
    snapshot.rows.retain(|r| r.id == 2);
    let live_unread = snapshot.unread;
    ui.accept(work(job, Ok(Response::AutoRead(Some(snapshot)))));
    assert!(ui.current().unwrap().read);
    assert_eq!(ui.page.rows.len(), 12);
    assert_eq!(ui.page.unread, live_unread);
    assert!(ui.pending.is_empty());
}

#[test]
fn unread_badges_are_not_guessed_if_committed_row_readback_failed() {
    let mut ui = fixture();
    ui.page.snapshot = Some(2);
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    let job = dispatch(&mut ui, due);
    let live_unread = ui.page.unread;
    ui.accept(work(job, Ok(Response::AutoRead(None))));
    assert!(!ui.current().unwrap().read);
    assert_eq!(ui.page.unread, live_unread);
    assert!(ui.dwell_deadline().is_none());
}

#[test]
fn moves_just_before_and_after_deadline_never_write_the_new_selection_early() {
    let step = Duration::from_nanos(1);
    let delay = Duration::from_secs(3);
    for (past_deadline, already_committed) in [(false, false), (true, false), (true, true)] {
        let mut ui = fixture();
        ui.page.snapshot = Some(31);
        let chosen = Instant::now();
        ui.select_for_dwell(chosen);
        let due = chosen + delay;
        let moved = if past_deadline {
            due + step
        } else {
            due - step
        };
        let previous = if past_deadline {
            Some(dispatch(&mut ui, due))
        } else {
            ui.schedule_dwell(moved, || panic!("not due yet")).unwrap();
            None
        };
        ui.index = 1;
        ui.select_for_dwell(moved);
        if let Some(job) = previous {
            assert!(
                matches!(&job.req, Request::AutoMarkRead { id: 1, cancel, .. }
                    if cancel.load(Ordering::Acquire))
            );
            let response = if already_committed {
                let mut fresh = ui.page.clone();
                fresh.rows.truncate(1);
                fresh.rows[0].read = true;
                fresh.rows[0].read_epoch += 1;
                fresh.unread -= 1;
                Response::AutoRead(Some(fresh))
            } else {
                Response::Idle
            };
            ui.accept(work(job, Ok(response)));
        }
        assert_eq!(ui.page.rows[0].read, already_committed);
        assert_eq!(ui.current().unwrap().id, 2);
        assert!(!ui.current().unwrap().read);
        assert_eq!(ui.dwell_deadline(), Some(moved + delay));
        ui.schedule_dwell(moved + delay - step, || panic!("inherited old time"))
            .unwrap();
        assert!(matches!(
            dispatch(&mut ui, moved + delay).req,
            Request::AutoMarkRead { id: 2, .. }
        ));
    }
}

#[test]
fn first_last_and_sole_unread_slots_remain_selected_after_a_confirmed_write() {
    for (len, from, target, key) in [(3, 1, 0, "gg"), (3, 0, 2, "G"), (1, 0, 0, "")] {
        let mut ui = fixture();
        ui.page.snapshot = Some(32);
        ui.page.rows.truncate(len);
        ui.page.total = Some(len);
        ui.page.unread = len;
        ui.page.sources[0].unread = len;
        ui.index = from;
        assert_eq!(ui.source.query, "is:unread");
        no_timer(&mut ui);
        if key.is_empty() {
            paint(&mut ui, 120, 40);
            pointer(&mut ui, MouseEventKind::Down(MouseButton::Left), 0);
        } else {
            chars(&mut ui, key);
        }
        assert_eq!(ui.index, target);
        let at = ui.dwell_deadline().unwrap();
        let job = dispatch(&mut ui, at);
        let id = target as i64 + 1;
        assert!(matches!(job.req, Request::AutoMarkRead { id: actual, .. } if actual == id));
        let mut result = ui.page.clone();
        let mut read = result.rows[target].clone();
        read.read = true;
        read.read_epoch += 1;
        result.rows = vec![read];
        result.unread -= 1;
        result.sources[0].unread -= 1;
        ui.accept(work(job, Ok(Response::AutoRead(Some(result)))));
        assert_eq!((ui.index, ui.page.total), (target, Some(len)));
        assert_eq!(ui.page.unread, len - 1);
        assert_eq!(ui.page.rows.len(), len);
        assert!(ui.current().unwrap().read);
        assert_eq!(
            ui.page
                .rows
                .iter()
                .filter(|row| row.read)
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            [id]
        );
        no_timer(&mut ui);
    }
}

#[test]
fn feed_completion_and_sidebar_count_updates_do_not_reset_continuous_selection() {
    let mut ui = fixture();
    ui.page.snapshot = Some(33);
    ui.page.rows[1].read_epoch = 7;
    chars(&mut ui, "j");
    let due = ui.dwell_deadline().unwrap();
    for updating in [true, false] {
        ui.accept(work(Job::default(), Ok(Response::UpdateRunning(updating))));
        assert_eq!(ui.updating, updating);
        assert_eq!(ui.dwell_deadline(), Some(due));
    }
    let mut page = ui.page.clone();
    page.rows[2].read_epoch += 1;
    page.rows[2].title = "Updated different story".into();
    page.unread += 1;
    page.sources[0].unread += 1;
    refresh_page(&mut ui, page);
    assert_eq!(ui.current().unwrap().id, 2);
    assert_eq!(ui.dwell_deadline(), Some(due));
    assert_eq!(ui.page.unread, 13);
    assert!(matches!(
        dispatch(&mut ui, due).req,
        Request::AutoMarkRead {
            id: 2,
            read_epoch: 7,
            ..
        }
    ));
}

#[test]
fn manual_read_and_unread_take_priority_before_dispatch_or_after_an_inflight_commit() {
    let tick = Duration::from_nanos(1);
    for (name, read) in [("read", true), ("unread_article", false)] {
        for (after, committed) in [(false, false), (true, false), (true, true)] {
            let mut ui = fixture();
            ui.page.snapshot = Some(34);
            chars(&mut ui, "j");
            let due = ui.dwell_deadline().unwrap();
            let in_flight = if after {
                Some(dispatch(&mut ui, due + tick))
            } else {
                ui.schedule_dwell(due - tick, || panic!("not due yet"))
                    .unwrap();
                ui.schedule_dwell(due, || Ok(true)).unwrap();
                None
            };
            ui.invoke(name);
            if let Some(job) = in_flight {
                assert!(matches!(&job.req, Request::AutoMarkRead { cancel, .. }
                        if cancel.load(Ordering::Acquire)));
                let result = if committed {
                    let mut snapshot = ui.page.clone();
                    snapshot.rows[1].read = true;
                    snapshot.rows[1].read_epoch += 1;
                    Response::AutoRead(Some(snapshot))
                } else {
                    Response::Idle
                };
                ui.accept(work(job, Ok(result)));
            }
            assert!(matches!(&ui.pending[0].req, Request::Action {name, ids, ..}
                    if name == (if read {"read"} else {"unread"}) && ids == &[2]));
            finish(
                &mut ui,
                Response::Message("Manual request completed".into()),
            );
            assert_eq!(ui.current().unwrap().read, read);
            if !read {
                let mut page = ui.page.clone();
                page.rows[1].read_epoch += 1;
                finish(&mut ui, Response::List(page));
                ui.select_for_dwell(due + tick);
            }
            no_timer(&mut ui);
        }
    }
}
