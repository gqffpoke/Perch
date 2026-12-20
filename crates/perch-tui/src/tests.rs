use super::*;
use crate::state::{Action, Focus, Mode, Panel};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::sync::atomic::Ordering;
use unicode_width::UnicodeWidthStr;

mod dwell_cases;

fn row(id: i64) -> Row {
    Row {
        id,
        feed_id: 7,
        feed: "テスト".into(),
        title: format!("日本語 #{id} e\u{301} 👨‍👩‍👧"),
        fetched: 1700000000000 - id * 60000,
        unconfirmed: id == 2,
        ..Default::default()
    }
}
fn fixture() -> Ui {
    let mut ui = Ui::new(Options {
        config: serde_json::json!({"ui":{"datetime":{"timezone":"UTC"}}}),
        ..Default::default()
    });
    ui.page = Page {
        rows: (1..=12).map(row).collect(),
        total: Some(12),
        unread: 12,
        sources: vec![Source {
            feed: Some(7),
            title: "テスト".into(),
            path: vec!["News".into()],
            unread: 12,
            ..Default::default()
        }],
        ..Default::default()
    };
    ui.rebuild_tree();
    ui
}
fn chars(ui: &mut Ui, keys: &str) {
    for c in keys.chars() {
        ui.key(KeyEvent::from(KeyCode::Char(c)));
    }
}
fn paint(ui: &mut Ui, w: u16, h: u16) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| render::render(ui, f)).unwrap();
}
fn article(id: i64) -> Article {
    Article {
        row: row(id),
        author: "記者".into(),
        body: "<p>本文 C# と.NET</p><a href='https://example.org'>Test</a>".into(),
        html: true,
        ..Default::default()
    }
}
fn finish(ui: &mut Ui, response: Response) {
    let job = ui.pending.pop_front().unwrap();
    ui.accept(work(job, Ok(response)));
}

#[test]
fn fr_article_001_navigation_and_preview_do_not_open() {
    let mut ui = fixture();
    chars(&mut ui, "j");
    assert!(ui.pending.is_empty());
    ui.tick(Instant::now() + Duration::from_millis(110));
    assert!(matches!(ui.pending[0].req, Request::Article(2)));
    finish(&mut ui, Response::Article(article(2)));
    assert!(ui.pending.is_empty());
    assert!(!ui.current().unwrap().read);
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(ui.detail.reader);
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,ids,..} if (name=="read"||name=="view") && ids==&[2])
    );
    finish(&mut ui, Response::Changed);
    assert!(ui.current().unwrap().read && !ui.current().unwrap().unconfirmed);
    chars(&mut ui, "J");
    assert_eq!(ui.current().unwrap().id, 3);
    assert!(ui.detail.value.is_none());
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(!ui.detail.reader);
    assert_eq!(ui.index, 2);
}
#[test]
fn read_only_and_browser_failures_never_mark_read() {
    let mut ui = fixture();
    ui.options.read_only = true;
    chars(&mut ui, "m*xb");
    ui.open_reader();
    assert!(ui.pending.is_empty() && !ui.current().unwrap().read);
    ui.options.read_only = false;
    ui.invoke("open");
    let job = ui.pending.pop_front().unwrap();
    ui.accept(work(job, Err("Browser unavailable".into())));
    assert!(!ui.current().unwrap().read);
}
#[test]
fn stale_results_and_cancelled_work_never_replace_current_selection() {
    let mut ui = fixture();
    ui.rebuild();
    let stale = ui.pending.pop_front().unwrap();
    let old_token = ui.cancel.clone();
    ui.scope(2);
    assert!(old_token.load(Ordering::Acquire));
    ui.accept(work(stale, Ok(Response::List(Page::default()))));
    assert_eq!(ui.page.rows.len(), 12);
    ui.pending.clear();
    ui.selected();
    ui.tick(Instant::now() + Duration::from_millis(100));
    let first = ui.pending.pop_front().unwrap();
    chars(&mut ui, "j");
    ui.accept(work(first, Ok(Response::Article(article(1)))));
    assert!(ui.detail.value.is_none());
}
#[test]
fn quit_requires_explicit_consent() {
    let mut ui = fixture();
    chars(&mut ui, "qqx");
    assert!(!ui.quit && ui.confirm.is_some());
    ui.key(KeyCode::Enter.into());
    assert!(!ui.quit && ui.confirm.is_none());
    chars(&mut ui, "qnqY");
    assert!(ui.quit);
    assert!(ui.pending.is_empty());
    let mut ui = fixture();
    ui.options.config["ui"]["confirm_quit"] = false.into();
    chars(&mut ui, "q");
    assert!(ui.quit && ui.confirm.is_none());
}

#[test]
fn shortcut_stops_at_quit_and_cancels_on_lost_focus() {
    let mut ui = fixture();
    chars(&mut ui, "a");
    apply_event(&mut ui, Event::FocusLost, None);
    assert!(ui.prefix.is_empty());
    ui.invoke_bindings(vec!["quit".into(), "move_next".into()]);
    assert!(ui.confirm.is_some());
    assert_eq!(ui.index, 0);
    ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(!ui.quit && ui.confirm.is_none());
    ui.options.config["ui"]["confirm_quit"] = false.into();
    ui.invoke_bindings(vec!["quit".into(), "move_next".into()]);
    assert!(ui.quit);
    assert_eq!(ui.index, 0);
}

#[test]
fn guide_policy_is_frozen_until_next_shortcut() {
    let mut ui = fixture();
    ui.options.guide_delay = Duration::ZERO;
    ui.options.key_timeout = Duration::ZERO;
    chars(&mut ui, "a");
    assert!(ui.show_prefix);
    ui.options.key_timeout = Duration::from_secs(1);
    ui.tick(ui.prefix_at + Duration::from_secs(60));
    assert!(ui.show_prefix);
    chars(&mut ui, "q");
    assert!(ui.prefix.is_empty() && ui.confirm.is_none());
    chars(&mut ui, "a");
    ui.tick(ui.prefix_at + Duration::from_secs(1));
    assert!(ui.prefix.is_empty() && !ui.show_prefix);
}

#[test]
fn key_prefix_help_timeout_and_confirmation() {
    let mut ui = fixture();
    chars(&mut ui, "a");
    let era = ui.prefix_at;
    ui.tick(era + Duration::from_millis(320));
    assert!(ui.show_prefix);
    ui.tick(era + Duration::from_millis(9999));
    assert!(ui.show_prefix);
    ui.tick(era + Duration::from_secs(10));
    assert!(ui.prefix.is_empty());
    ui.pending.clear();
    chars(&mut ui, "aA");
    assert!(
        matches!(&ui.pending[0].req,Request::Bulk{snapshot:0,operation,..} if operation=="all_read")
    );
    finish(
        &mut ui,
        Response::BulkPreview {
            token: 8,
            count: 12,
            undoable: true,
            summary: "All".into(),
        },
    );
    chars(&mut ui, "n");
    assert!(ui.pending.is_empty());
    chars(&mut ui, "af");
    assert!(
        matches!(&ui.pending[0].req,Request::Bulk{snapshot:0,operation,value,..} if operation=="feed_read" && value=="7")
    );
}
#[test]
fn search_debounce_and_history_keep_japanese_intact() {
    let mut ui = fixture();
    chars(&mut ui, "/本");
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "本");
    assert!(ui.pending.is_empty());
    ui.tick(Instant::now() + Duration::from_millis(240));
    assert!(
        matches!(&ui.pending[0].req,Request::List{query,incremental:true,..} if query.contains('本')&&query.contains("is:unread"))
    );
    let prev = ui.cancel.clone();
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(prev.load(Ordering::Acquire));
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            incremental: false,
            ..
        }
    ));
    ui.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    ui.key(KeyEvent::from(KeyCode::Up));
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "本");
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.source.query, "is:unread");
}
#[test]
fn bulk_cancellation_invalidates_the_preview_and_does_not_commit() {
    let mut ui = fixture();
    ui.page.snapshot = Some(52);
    chars(&mut ui, "ar");
    let job = ui.pending.pop_front().unwrap();
    let Request::Bulk { cancel, .. } = &job.req else {
        panic!("Expected bulk preview")
    };
    ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(cancel.load(Ordering::Acquire));
    ui.accept(work(
        job,
        Ok(Response::BulkPreview {
            token: 2,
            count: 12,
            undoable: true,
            summary: "read".into(),
        }),
    ));
    assert!(ui.bulk_confirm.is_none());
    assert!(ui.pending.is_empty());
}
#[test]
fn older_read_uses_strict_frozen_cutoff_and_reference_id() {
    let mut ui = fixture();
    ui.page.snapshot = Some(52);
    ui.index = 1;
    chars(&mut ui, "ao");
    let time = ui.page.rows[1].fetched;
    assert!(
        matches!(&ui.pending[0].req,Request::Bulk{selection:Selection{range:Some((0,11)),older:Some((2,cutoff)),..},operation,..} if *cutoff==time && operation=="read")
    );
}
#[test]
fn progressive_article_body_and_embedded_links() {
    let mut ui = fixture();
    let a = article(1);
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    paint(&mut ui, 80, 24);
    chars(&mut ui, "/本文");
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.detail.top, 0);
    chars(&mut ui, "l");
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="open_url"&&value=="https://example.org/")
    );
}
#[test]
fn pointer_select_drag_double_click_and_resize() {
    let mut ui = fixture();
    paint(&mut ui, 160, 45);
    let x = ui.view.geo.articles.x;
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    ui.mouse(mouse(down, x + 2, 2));
    assert_eq!(ui.index, 1);
    assert!(ui.pending.is_empty());
    ui.mouse(mouse(drag, x + 2, 5));
    assert_eq!(ui.picked.len(), 4);
    ui.mouse(mouse(MouseEventKind::Up(MouseButton::Left), x + 2, 5));
    ui.mouse(mouse(down, x - 1, 2));
    ui.mouse(mouse(drag, 45, 2));
    assert!(ui.view.side > 20);
    ui.mouse(mouse(down, x + 3, 3));
    ui.mouse(mouse(down, x + 3, 3));
    assert!(ui.detail.reader);
}
#[test]
fn responsive_mixed_script_snapshots() {
    for (w, h) in [
        (40, 10),
        (80, 24),
        (100, 30),
        (120, 35),
        (160, 45),
        (200, 60),
        (300, 100),
    ] {
        let mut ui = fixture();
        ui.page.rows[0].title.push_str("\x1b[2J\x07");
        let capture =
            snapshot(ui.page.clone(), Some(article(1)), ui.options.clone(), w, h).unwrap();
        assert_eq!(capture.lines().count(), usize::from(h));
        assert!(capture.contains("日本語") && capture.contains("All Unread"));
        assert!(!capture.contains(['\x1b', '\x07']));
        for line in capture.lines() {
            assert!(line.width() <= usize::from(w), "{line:?}");
        }
        assert!(!capture.contains("Preview"));
        assert_eq!(capture.contains("Feeds"), w >= 80);
        for mode in [Mode::Horizontal, Mode::Stacked, Mode::Two, Mode::Single] {
            ui.view.mode = mode;
            paint(&mut ui, w, h);
            assert_eq!(ui.current().unwrap().id, 1);
            assert_eq!(ui.view.focus, Focus::Articles);
        }
    }
}
#[test]
fn terminal_smaller_than_minimum_never_panics() {
    for (w, h) in [(1, 1), (7, 3), (20, 5), (59, 5), (67, 4), (100, 1)] {
        let mut ui = fixture();
        paint(&mut ui, w, h);
        ui.invoke("palette");
        paint(&mut ui, w, h);
        ui.back(false);
        ui.open_reader();
        paint(&mut ui, w, h);
    }
}

#[test]
fn hidden_or_unknown_total_never_stops_at_page_one() {
    let mut ui = fixture();
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = None;
    chars(&mut ui, "G");
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 150,
            reuse: true,
            ..
        }
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(151), row(152)],
            total: Some(152),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 152);
}
#[test]
fn explicit_folders_appear_once() {
    let mut ui = fixture();
    ui.page.sources.push(Source {
        title: "News".into(),
        query: "folder:\"News\"".into(),
        unread: 12,
        ..Default::default()
    });
    ui.rebuild_tree();
    let folders = ui
        .tree
        .iter()
        .filter(|s| s.title == "News")
        .collect::<Vec<_>>();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].unread, 12);
}
#[test]
fn external_update_preserves_order_and_never_includes_new_rows() {
    let mut ui = fixture();
    ui.index = 1;
    let mut fresh = ui.page.clone();
    fresh.rows[1].starred = true;
    fresh.rows.reverse();
    fresh.rows.insert(0, row(47));
    fresh.total = None;
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    assert!(matches!(&ui.pending[0].req,Request::Action{name,..} if name=="refresh_rows"));
    finish(&mut ui, Response::List(fresh));
    assert_eq!(ui.page.rows.len(), 12);
    assert_eq!(ui.current().unwrap().id, 2);
    assert!(ui.current().unwrap().starred);
    assert_eq!(ui.page.total, Some(12));
}
#[test]
fn unicode_space_completion_preserves_prefix() {
    let mut ui = fixture();
    chars(&mut ui, "/abc　ti");
    ui.key(KeyEvent::from(KeyCode::Tab));
    assert!(
        ui.prompt
            .as_ref()
            .unwrap()
            .editor
            .value
            .starts_with("abc　")
    );
}
#[test]
fn code_navigation_ignores_number_shortcuts_in_reader() {
    let mut ui = fixture();
    ui.open_reader();
    chars(&mut ui, "2");
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "2");
}
#[test]
fn read_command_does_not_acknowledge_unseen_revision() {
    let mut ui = fixture();
    ui.index = 1;
    chars(&mut ui, "m");
    finish(&mut ui, Response::Changed);
    assert!(ui.current().unwrap().read && ui.current().unwrap().unconfirmed);
}
#[test]
fn failed_image_fetch_is_not_silently_displayed() {
    #[cfg(feature = "inline-images")]
    {
        let done = work(Job::default(), Ok(Response::Image(vec![0, 1, 2, 3])));
        assert!(done.result.is_err());
        assert!(done.image.is_none());
    }
    #[cfg(not(feature = "inline-images"))]
    {
        let mut ui = fixture();
        ui.invoke("images");
        assert!(ui.prompt.is_none());
        assert!(ui.pending.is_empty());
    }
}

#[test]
fn title_results_do_not_split_words_and_reader_lays_out_progressively() {
    let text = "A little bakery ".repeat(8000);
    let doc = document::Document::parse(
        &Article {
            body: text,
            ..Default::default()
        },
        false,
    );
    let mut layout = document::Layout::default();
    layout.ensure(&doc, 11, 3);
    assert_eq!(layout.copy(&doc, 0, 0).trim_end(), "A little");
    assert!(layout.len() <= 4);
    layout.ensure(&doc, 11, 17);
    assert_eq!(layout.len(), 17);
}
#[test]
fn candidate_selection_keeps_original_site_and_profile_instead_of_promoting_link() {
    let mut ui = fixture();
    chars(&mut ui, "fahttps://example.org");
    ui.key(KeyEvent::from(KeyCode::Tab));
    chars(&mut ui, "public-api");
    ui.submit();
    assert!(ui.confirm.is_none());
    finish(
        &mut ui,
        Response::Panel {
            title: "Available feeds".into(),
            lines: vec![
                "https://example.org/a".into(),
                "https://example.org/b".into(),
            ],
        },
    );
    chars(&mut ui, "j");
    ui.key(KeyEvent::from(KeyCode::Enter));
    chars(&mut ui, "News/Rust");
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.panel.as_ref().unwrap().index, 1);
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "News/Rust");
    ui.submit();
    assert!(ui.confirm.is_none());
    let Request::Action { value, .. } = &ui.pending[0].req else {
        panic!("Subscribe must submit action")
    };
    let options = serde_json::from_str::<serde_json::Value>(value).unwrap();
    assert_eq!(options["url"], "https://example.org");
    assert_eq!(options["auth"], "public-api");
    assert_eq!(options["folder"], "News/Rust");
    assert_eq!(options["candidate"], 2);
    assert_eq!(options["expected_candidate"], "https://example.org/b");
}
#[test]
fn scope_navigation_reaches_offscreen_unread_results() {
    let mut ui = fixture();
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = Some(151);
    ui.index = 149;
    chars(&mut ui, "n");
    assert!(matches!(
        &ui.pending[0].req,
        Request::List { offset: 150, .. }
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(151)],
            total: Some(151),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 151);
}
#[test]
fn pressing_enter_in_tree_does_not_require_article() {
    let mut ui = fixture();
    ui.page.rows.clear();
    ui.view.focus = Focus::Feeds;
    ui.nav = ui.tree.iter().position(|s| s.feed == Some(7)).unwrap();
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.source.feed, Some(7));
    assert_eq!(ui.view.focus, Focus::Articles);
}
#[test]
fn configured_alias_sequence_invokes_ordered_commands() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"commands":{"aliases":{"triage":[{"command":"star"},{"command":"move_next"}]}}});
    ui.invoke("triage");
    assert_eq!(ui.index, 0);
    assert!(matches!(&ui.pending[0].req,Request::Action{name,ids,..} if name=="star"&&ids==&[1]));
    finish(&mut ui, Response::Changed);
    assert_eq!(ui.index, 1);
}

#[test]
fn failed_or_interrupted_action_cannot_continue_a_binding() {
    for interrupted in [false, true] {
        let mut ui = fixture();
        ui.invoke_bindings(vec!["star".into(), "quit".into()]);
        let job = ui.pending.pop_front().unwrap();
        assert!(ui.confirm.is_none());
        if interrupted {
            chars(&mut ui, "j");
        }
        ui.accept(work(
            job,
            if interrupted {
                Ok(Response::Changed)
            } else {
                Err("Rejected".into())
            },
        ));
        assert!(ui.confirm.is_none());
    }
}

#[test]
fn unavailable_alias_and_link_actions_are_not_offered() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"commands":{"aliases":{"triage":[{"command":"star"},{"command":"move_next"}]}}});
    ui.view.focus = Focus::Feeds;
    assert!(ui.blocked("triage").is_some());
    assert!(ui.blocked("copy_title").is_some());
    ui.view.focus = Focus::Articles;
    assert!(ui.blocked("links").is_some());
    ui.options.read_only = true;
    assert!(ui.blocked("list_read").is_some());
}

#[test]
fn leaving_reader_supersedes_next_page_before_marking() {
    let mut ui = fixture();
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = Some(151);
    ui.index = 149;
    ui.detail.reader = true;
    chars(&mut ui, "J");
    let late = ui.pending.pop_front().unwrap();
    assert!(ui.read_next);
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.accept(work(
        late,
        Ok(Response::List(Page {
            rows: vec![row(151)],
            total: Some(151),
            ..Default::default()
        })),
    ));
    assert!(!ui.detail.reader && !ui.read_next);
    assert_eq!(ui.current().unwrap().id, 150);
    assert!(ui.pending.is_empty());
}

#[test]
fn fixed_width_settings_are_columns_until_reset() {
    let mut ui = fixture();
    ui.options.config =
        serde_json::json!({"ui":{"layout":{"sidebar_width":"28","preview_width":"52"}}});
    ui.view.configure(&ui.options);
    for w in [140, 180] {
        paint(&mut ui, w, 30);
        assert_eq!(ui.view.geo.feeds.width, 28);
        assert_eq!(ui.view.geo.preview.width, 52);
    }
    chars(&mut ui, "z=");
    paint(&mut ui, 160, 30);
    assert_eq!(ui.view.geo.feeds.width, 32);
    assert_eq!(ui.view.geo.preview.width, 64);
}

#[test]
fn ctrl_c_cancels_running_update_but_quits_when_idle() {
    let mut ui = fixture();
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    ui.accept(work(Job::default(), Ok(Response::UpdateRunning(true))));
    ui.key(ctrl_c);
    assert!(!ui.quit);
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="update" && value=="cancel")
    );
    finish(&mut ui, Response::Message("Cancellation requested.".into()));
    ui.accept(work(Job::default(), Ok(Response::UpdateRunning(false))));
    ui.key(ctrl_c);
    assert!(!ui.quit && ui.confirm.is_some());
    chars(&mut ui, "y");
    assert!(ui.quit);
}

#[cfg(feature = "inline-images")]
#[test]
fn image_save_requires_explicit_path_and_does_not_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("preview.png");
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    let mut ui = fixture();
    ui.options.privacy_epoch = 37;
    paint(&mut ui, 100, 30);
    ui.action_on("image", vec![], "https://example.org/image.png");
    finish(&mut ui, Response::Image(bytes.clone()));
    assert!(ui.image.is_some());
    chars(&mut ui, "s");
    assert!(ui.prompt.is_some());
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(ui.prompt.is_none() && ui.image.is_some());
    assert!(ui.pending.is_empty());
    chars(&mut ui, "s");
    ui.prompt
        .as_mut()
        .unwrap()
        .editor
        .insert(dest.to_str().unwrap());
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(!dest.exists());
    let job = ui.pending.pop_front().unwrap();
    let Request::SaveImage(image) = job.req else {
        panic!("export must go through the backend privacy gate");
    };
    assert_eq!(image.privacy_epoch, 37);
    assert_eq!(image.path, dest.to_str().unwrap());
    let result = save_image(&image);
    assert!(matches!(result, Ok(Response::Message(_))));
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    std::fs::write(&dest, b"keep me").unwrap();
    assert!(save_image(&image).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep me");
}

#[test]
fn million_selection_uses_constant_request_and_random_access() {
    let mut ui = fixture();
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = Some(1_000_000);
    ui.page.snapshot = Some(73);
    chars(&mut ui, "aaG");
    assert_eq!(ui.selected_count(), 1_000_000);
    assert!(ui.picked.is_empty());
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 999900,
            reuse: true,
            ..
        }
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: (999901..=1000000).map(row).collect(),
            total: Some(1_000_000),
            snapshot: Some(73),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 1_000_000);
    chars(&mut ui, "gg");
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 0,
            reuse: true,
            ..
        }
    ));
}

#[test]
fn million_visual_range_requires_explicit_consent_for_no_undo() {
    let mut ui = fixture();
    ui.page.rows = (1..=150).map(row).collect();
    ui.page.total = Some(1_000_000);
    ui.page.snapshot = Some(73);
    ui.index = 25;
    chars(&mut ui, "vG");
    finish(
        &mut ui,
        Response::List(Page {
            rows: (999901..=1000000).map(row).collect(),
            total: Some(1_000_000),
            snapshot: Some(73),
            ..Default::default()
        }),
    );
    assert_eq!(ui.selected_count(), 999_975);
    assert!(ui.picked.is_empty());
    chars(&mut ui, "m");
    assert!(
        matches!(&ui.pending[0].req,Request::Bulk{operation,snapshot:73, selection:Selection{range:Some((25,999999)),..}, phase:BulkPhase::Preview,..} if operation=="read")
    );
    finish(
        &mut ui,
        Response::BulkPreview {
            token: 44,
            count: 999_975,
            undoable: false,
            summary: "Read".into(),
        },
    );
    assert!(ui.bulk_confirm.is_some());
    chars(&mut ui, "n");
    assert!(ui.pending.is_empty());
    chars(&mut ui, "m");
    finish(
        &mut ui,
        Response::BulkPreview {
            token: 45,
            count: 999_975,
            undoable: false,
            summary: "Read".into(),
        },
    );
    chars(&mut ui, "y");
    assert!(matches!(
        &ui.pending[0].req,
        Request::Bulk {
            phase: BulkPhase::Commit {
                token: 45,
                allow_no_undo: true
            },
            ..
        }
    ));
}

#[test]
fn snapshot_refresh_preserves_positions_even_when_a_row_disappears() {
    let mut ui = fixture();
    ui.page.snapshot = Some(7);
    ui.index = 1;
    let mut refreshed = ui.page.clone();
    refreshed.rows[0] = Row {
        id: 1,
        title: "[No longer available]".into(),
        read: true,
        removed: true,
        ..Default::default()
    };
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    finish(&mut ui, Response::List(refreshed));
    assert_eq!(ui.current().unwrap().id, 2);
    assert!(ui.page.rows[0].removed);
    assert_eq!(ui.page.total, Some(12));
    assert_eq!(ui.index, 1);
}

#[test]
fn search_runtime_settings_cancel_stale_queries_and_cap_history() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"search":{"debounce":"250ms","history_limit":2}});
    for q in ["/日本", "/語", "/山"] {
        ui.filter.clear();
        ui.pending.clear();
        chars(&mut ui, q);
        let expires = ui.search_at.unwrap();
        ui.tick(expires - Duration::from_millis(30));
        assert!(
            !ui.pending
                .iter()
                .any(|j| matches!(j.req, Request::List { .. }))
        );
        ui.tick(expires);
        let cancel = ui.cancel.clone();
        chars(&mut ui, "語");
        assert!(cancel.load(Ordering::Acquire));
        ui.key(KeyEvent::from(KeyCode::Enter));
    }
    assert_eq!(ui.history.len(), 2);
    ui.accept(work(
        Job::default(),
        Ok(Response::Options(Options {
            config: serde_json::json!({"search":{"history_limit":0,"debounce":"150ms"}}),
            ..Default::default()
        })),
    ));
    assert!(ui.history.is_empty());
    assert_eq!(ui.search_debounce(), Duration::from_millis(150));
}

#[test]
fn ui_state_persists_layout_and_numeric_location_but_never_search_text() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    ui.view.mode = Mode::Stacked;
    ui.offset = 300;
    ui.index = 2;
    ui.filter = "secret query".to_string();
    ui.history.push(ui.filter.clone());
    ui.save_ui_state();
    let Request::Action { name, value, .. } = &ui.pending[0].req else {
        panic!("Expected ui_state save")
    };
    assert_eq!(name, "ui_state_save");
    assert!(!value.contains("secret"));
    let cfg = serde_json::from_str(value).unwrap();
    let mut restored = Ui::new(Options {
        ui_state: Some(cfg),
        ..Default::default()
    });
    assert_eq!(restored.view.mode, Mode::Stacked);
    assert_eq!(restored.view.focus, Focus::Feeds);
    restored.initial_list();
    assert!(matches!(
        &restored.pending[0].req,
        Request::List { offset: 0, .. }
    )); // filtered position is not persisted
    assert!(restored.history.is_empty());
    let mut ro = Ui::new(Options {
        read_only: true,
        ..Default::default()
    });
    ro.save_ui_state();
    assert!(ro.pending.is_empty());
    let mut disabled = Ui::new(Options {
        config: serde_json::json!({"general":{"remember_ui":false}}),
        ..Default::default()
    });
    disabled.save_ui_state();
    assert!(disabled.pending.is_empty());
}

#[test]
fn notice_enters_internal_reader_without_changing_list_position() {
    let mut ui = fixture();
    ui.index = 4;
    ui.panel = Some(state::Panel {
        kind: "notifications".into(),
        lines: vec!["2026-12-16T01:00:00Z  #808  success  rule".into()],
        ..Default::default()
    });
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(ui.pending[0].req, Request::Article(808)));
    finish(&mut ui, Response::Article(article(808)));
    assert!(ui.detail.reader && ui.detail.value.as_ref().unwrap().row.id == 808);
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,ids,..} if name=="view" && ids==&[808])
    );
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.current().unwrap().id, 5);
}

#[test]
fn right_click_opens_a_context_specific_menu() {
    let mut ui = fixture();
    paint(&mut ui, 160, 45);
    let x = ui.view.geo.articles.x;
    ui.mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: x + 2,
        row: 2,
        modifiers: KeyModifiers::NONE,
    });
    assert!(ui.panel.as_ref().is_some_and(
        |p| p.kind == "context_menu" && p.lines.iter().any(|l| l.contains("Open reader"))
    ));
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(ui.detail.reader);
}

#[test]
fn reader_copy_includes_whole_wide_grapheme_under_partial_selection() {
    let mut ui = fixture();
    let a = Article {
        body: "a語e\u{301}b".into(),
        ..article(1)
    };
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    paint(&mut ui, 100, 20);
    ui.detail.selection = Some(((0, 2), (0, 3)));
    chars(&mut ui, "y");
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="copy" && value=="語e\u{301}")
    );
}

#[test]
fn context_keymap_covers_normal_global_reader_and_input() {
    let mut ui = fixture();
    ui.options.keymap = serde_json::json!({
        "normal":{"F3":"move_next"},
        "global":{"J":"help"},
        "reader":{"J":"back"},
        "search":{"Alt+c":"back"}
    });
    ui.key_tables = keys::Tables::new(&ui.options);
    ui.key(KeyEvent::from(KeyCode::F(3)));
    assert_eq!(ui.current().unwrap().id, 2);
    ui.open_reader();
    chars(&mut ui, "J");
    assert!(!ui.detail.reader);
    chars(&mut ui, "/abc");
    ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
    assert!(ui.prompt.is_none());
}

#[test]
#[ignore = "opt-in UI-only measurements using an isolated fake million-row backend"]
fn million_snapshot_ui_input_draw_benchmark() {
    const TOTAL: usize = 1_000_000;
    let cases = [
        "startup", "j", "G", "End", "gg", "Ctrl+A", "aa", "ar", "au", "ao", "af", "aA", "cancel",
        "clear", "commit", "undo", "redo",
    ];
    for case in cases {
        let mut times = Vec::new();
        let mut jobs = 0;
        for i in 0..25 {
            let mut ui = fixture();
            fn page(offset: usize) -> Page {
                Page {
                    rows: (offset..offset.saturating_add(150).min(TOTAL))
                        .map(|n| row(n as i64 + 1))
                        .collect(),
                    total: Some(TOTAL),
                    snapshot: Some(97),
                    ..Default::default()
                }
            }
            if case == "gg" {
                ui.offset = 999900;
            }
            ui.page = page(ui.offset);
            let mut terminal = Terminal::new(TestBackend::new(160, 45)).unwrap();
            if case != "startup" {
                terminal.draw(|f| render::render(&mut ui, f)).unwrap();
            }
            if matches!(case, "cancel" | "commit") {
                chars(&mut ui, "ar");
                if case == "commit" {
                    finish(
                        &mut ui,
                        Response::BulkPreview {
                            token: 9,
                            count: TOTAL,
                            undoable: false,
                            summary: "read".into(),
                        },
                    );
                }
            } else if case == "clear" {
                chars(&mut ui, "aa");
            }
            let started = Instant::now();
            match case {
                "startup" => ui.initial_list(),
                "End" => ui.key(KeyEvent::from(KeyCode::End)),
                "Ctrl+A" => ui.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                "cancel" => ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
                "clear" => ui.key(KeyEvent::from(KeyCode::Esc)),
                "commit" => chars(&mut ui, "y"),
                "undo" => chars(&mut ui, "u"),
                "redo" => ui.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
                _ => chars(&mut ui, case),
            }
            if matches!(case, "undo" | "redo") {
                assert!(
                    matches!(&ui.pending.front().unwrap().req,Request::Action{name,..} if name==case)
                );
            }
            while let Some(job) = ui.pending.pop_front() {
                if i >= 5 {
                    jobs += 1;
                }
                let response = match &job.req {
                    Request::List { offset, .. } => Response::List(page(*offset)),
                    Request::Bulk {
                        phase: BulkPhase::Preview,
                        ..
                    } => Response::BulkPreview {
                        token: 9,
                        count: TOTAL,
                        undoable: false,
                        summary: "read".into(),
                    },
                    Request::Bulk {
                        phase: BulkPhase::Commit { .. },
                        ..
                    } => Response::Message("Simulated commit".into()),
                    _ => Response::Message("Simulated callback".into()),
                };
                ui.accept(work(job, Ok(response)));
            }
            terminal.draw(|f| render::render(&mut ui, f)).unwrap();
            if i >= 5 {
                times.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            assert!(ui.page.rows.len() <= 150);
            assert!(ui.picked.is_empty() && ui.included.is_empty() && ui.excluded.is_empty());
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{case:>8} p50={:.3} p95={:.3} max={:.3} ms, {jobs}/20 callback requests",
            times[9], times[18], times[19]
        );
    }
}

#[test]
fn tag_matrix_off_page_counts_and_commits_one_atomic_patch() {
    let mut ui = fixture();
    ui.page.total = Some(800);
    ui.page.snapshot = Some(37);
    chars(&mut ui, "aatt");
    assert!(matches!(&ui.pending[0].req,Request::Bulk {operation,..} if operation=="tag_stats"));
    finish(
        &mut ui,
        Response::Panel {
            title: "Tags".into(),
            lines: vec!["[✓] A".into(), "[-] B".into(), "[ ] C".into()],
        },
    );
    chars(&mut ui, " j j ");
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(
        matches!(&ui.pending[0].req,Request::Bulk{operation,value,selection:Selection{range:Some((0,799)),..},..}
        if operation=="tag_patch" && serde_json::from_str::<serde_json::Value>(value).unwrap()==serde_json::json!([
            {"name":"A","add":false},{"name":"B","add":true},{"name":"C","add":true}
        ]))
    );
}

#[test]
fn undo_redo_keys_dispatch_actions_without_materializing_the_view() {
    let mut ui = fixture();
    ui.page.total = Some(1_000_000);
    ui.page.snapshot = Some(37);
    chars(&mut ui, "aau");
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,ids,..} if name=="undo" && ids.is_empty())
    );
    ui.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(
        matches!(&ui.pending[1].req,Request::Action{name,ids,..} if name=="redo" && ids.is_empty())
    );
}

#[test]
fn hot_reload_does_not_undo_runtime_pane_changes_when_setting_unrelated() {
    let mut ui = fixture();
    chars(&mut ui, "zfzpzl");
    let before = ui.view.mode;
    ui.accept(work(
        Job::default(),
        Ok(Response::Options(Options {
            config: serde_json::json!({"search":{"debounce":"225ms"}}),
            ..Default::default()
        })),
    ));
    assert!(!ui.view.sidebar && !ui.view.preview);
    assert_eq!(ui.view.mode, before);
    assert_eq!(ui.search_debounce(), Duration::from_millis(225));
}
#[test]
fn old_poll_does_not_enqueue_old_page_refresh_under_replacement_serial() {
    let mut ui = fixture();
    ui.page.snapshot = Some(7);
    ui.rebuild();
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    assert_eq!(ui.pending.len(), 1);
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(99)],
            snapshot: Some(8),
            total: Some(1),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 99);
    assert!(ui.pending.is_empty());
}

#[test]
fn refresh_must_match_requested_snapshot_and_may_not_invent_removals() {
    let mut ui = fixture();
    ui.page.snapshot = Some(7);
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    let refresh = ui.pending.pop_front().unwrap();
    assert!(
        matches!(&refresh.req,Request::Action{name,value,..} if name=="refresh_rows" && value=="7")
    );
    // A response can include a newer token even though IDs belong to the old page.
    ui.page.snapshot = Some(8);
    let mut newer = ui.page.clone();
    newer.rows.clear();
    ui.accept(work(refresh, Ok(Response::List(newer))));
    assert_eq!(ui.current().unwrap().id, 1);
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    finish(
        &mut ui,
        Response::List(Page {
            snapshot: Some(8),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 1);
    assert_eq!(ui.page.total, Some(12));
}

#[test]
fn every_default_command_is_executable_or_has_a_specific_disabled_reason() {
    use std::collections::BTreeSet;
    let commands: BTreeSet<_> = keys::BINDINGS
        .iter()
        .chain(keys::READER)
        .map(|(_, cmd)| *cmd)
        .collect();
    for cmd in commands {
        let mut ui = fixture();
        if keys::READER.iter().any(|(_, name)| *name == cmd) {
            ui.detail.reader = true;
        }
        ui.invoke(cmd);
        assert!(
            !ui.note
                .as_ref()
                .is_some_and(|(text, _, _)| text.contains("Unknown command")),
            "{cmd} is not wired"
        );
    }
}

#[test]
fn visual_uses_pane_binding_then_its_override_and_dialog_chord_does_not_leak() {
    let mut ui = fixture();
    let opts = Options {
        keymap: serde_json::json!({
            "global":{"F3":"first"},
            "articles":{"F3":"move_next"},
            "visual":{"F4":"last"},
            "reader":{"2":"back"},
            "dialog":{"gg":"back"},
            "help":{"F4":"back"}
        }),
        ..Default::default()
    };
    ui.accept(work(Job::default(), Ok(Response::Options(opts))));
    chars(&mut ui, "v");
    ui.key(KeyEvent::from(KeyCode::F(3)));
    assert_eq!(ui.current().unwrap().id, 2);
    ui.key(KeyEvent::from(KeyCode::F(4)));
    assert_eq!(ui.current().unwrap().id, 12);
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.open_reader();
    chars(&mut ui, "2");
    assert!(!ui.detail.reader && ui.prompt.is_none());
    ui.invoke("context_menu");
    chars(&mut ui, "gg");
    assert!(ui.panel.is_none());
    ui.invoke("help");
    ui.key(KeyEvent::from(KeyCode::F(4)));
    assert!(ui.panel.is_none());
}

#[test]
fn feeds_cannot_modify_background_article() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    chars(&mut ui, "m");
    ui.invoke_bindings(vec!["toggle_read".into(), "quit".into()]);
    assert!(ui.pending.is_empty() && ui.confirm.is_none());
}

#[test]
fn command_search_requires_explicit_execution() {
    let mut ui = fixture();
    ui.invoke("command");
    chars(&mut ui, "raed toggle | xyzxyz");
    assert!(ui.prompt.as_ref().unwrap().items[0].starts_with("toggle_read"));
    ui.submit();
    assert!(ui.prompt.is_some() && ui.pending.is_empty());
}
#[test]
fn setting_enter_saves_and_escape_discards() {
    let mut ui = fixture();
    let edit = r#"ui.layout.mode="stacked""#;
    for key in [KeyCode::Esc, KeyCode::Enter] {
        ui.invoke("config_set");
        chars(&mut ui, edit);
        ui.key(KeyEvent::from(key));
        assert!(ui.confirm.is_none() && ui.prompt.is_none());
        if key == KeyCode::Esc {
            assert!(ui.pending.is_empty());
        }
    }
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="config_set"&&value==edit)
    );
}

#[cfg(feature = "inline-images")]
#[test]
fn full_screen_image_y_copies_its_url_without_a_second_fetch() {
    let mut ui = fixture();
    paint(&mut ui, 80, 24);
    let url = "https://example.test/image.png";
    ui.action_on("image", vec![1], url);
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 4)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    finish(&mut ui, Response::Image(bytes.into_inner()));
    assert!(ui.image.is_some());
    chars(&mut ui, "y");
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="copy"&&value==url)
    );
    assert!(ui.image.is_some());
}

#[test]
fn idle_has_no_periodic_frame_tick_and_wait_is_bounded_while_fetching() {
    let mut ui = fixture();
    let now = Instant::now();
    ui.last_poll = now;
    assert_eq!(next_wait(&ui, now), Duration::from_secs(1));
    ui.preview_at = Some(now + Duration::from_millis(70));
    assert_eq!(next_wait(&ui, now), Duration::from_millis(70));
    ui.busy = Some(now);
    assert!(next_wait(&ui, now) <= Duration::from_millis(8));
}
#[test]
fn pointer_hover_neither_changes_selection_nor_dirties_the_frame() {
    let mut ui = fixture();
    paint(&mut ui, 160, 45);
    ui.dirty = false;
    let place = ui.view.geo.articles;
    ui.mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: place.x + 3,
        row: place.y + 2,
        modifiers: KeyModifiers::NONE,
    });
    assert!(!ui.dirty);
    assert_eq!(ui.current().unwrap().id, 1);
    assert!(ui.pending.is_empty());
}

fn initial_prefix(
    ui: &mut Ui,
    snapshot: u64,
    rows: Vec<Row>,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    ui.rebuild();
    let token = ui.cancel.clone();
    let sources = ui.page.sources.clone();
    finish(
        ui,
        Response::List(Page {
            rows,
            sources,
            snapshot: Some(snapshot),
            building: true,
            ..Default::default()
        }),
    );
    token
}

#[test]
fn progressive_prefix_can_be_read_visually_but_no_mass_change_until_ready() {
    let mut ui = fixture();
    let cancel = initial_prefix(&mut ui, 9, (1..=150).map(row).collect());
    assert_eq!(ui.page.total, None);
    chars(&mut ui, "a");
    assert!(ui.prefix.is_empty());
    for cmd in [
        "select_all",
        "list_read",
        "list_unread",
        "older_read",
        "feed_read",
        "all_read",
        "last",
    ] {
        ui.invoke(cmd);
    }
    assert_eq!(ui.selected_count(), 0);
    assert!(ui.pending.is_empty());
    assert!(!cancel.load(Ordering::Acquire));
    chars(&mut ui, "vjj");
    assert_eq!(ui.selected_count(), 3);
    chars(&mut ui, "m");
    assert!(
        ui.pending.is_empty(),
        "Visual multi-mutation may not use a partial snapshot"
    );
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(&ui.pending[0].req,Request::Action{name,ids,..} if name=="view" && ids==&[3]));
    finish(&mut ui, Response::Changed);
    let original = ui.index;
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 9,
            total: 1_000_000,
        }),
    ));
    assert_eq!(ui.page.total, Some(1_000_000));
    assert_eq!(ui.index, original);
    assert!(ui.detail.reader);
    assert!(ui.pending.is_empty());
}

#[test]
fn progressive_deferred_page_does_not_cancel_scan_and_waits_for_exact_total() {
    let mut ui = fixture();
    let t = initial_prefix(&mut ui, 10, (1..=150).map(row).collect());
    ui.index = 149;
    chars(&mut ui, "j");
    assert_eq!(ui.current().unwrap().id, 150);
    assert_eq!(ui.page.total, None);
    assert!(!t.load(Ordering::Acquire));
    assert!(ui.pending.is_empty());
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 10,
            total: 151,
        }),
    ));
    let next = ui.pending.front().unwrap();
    assert!(matches!(
        next.req,
        Request::List {
            offset: 150,
            reuse: true,
            ..
        }
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(151)],
            snapshot: Some(10),
            total: Some(151),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 151);
}

#[test]
fn progressive_cancel_and_replacement_reject_stale_completions() {
    for key in ["Esc", "Ctrl+c"] {
        let mut ui = fixture();
        let cancel = initial_prefix(&mut ui, 30, vec![row(1)]);
        if key == "Esc" {
            ui.key(KeyEvent::from(KeyCode::Esc));
        } else {
            ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        }
        assert!(cancel.load(Ordering::Acquire));
        assert!(!ui.quit && !ui.page.building);
        assert!(
            matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="browse_cancel"&&value=="30")
        );
        ui.pending.clear();
        ui.accept(work(
            Job::default(),
            Ok(Response::BrowseReady {
                snapshot: 30,
                total: 999,
            }),
        ));
        chars(&mut ui, "aA");
        assert!(ui.pending.is_empty());
        assert_eq!(ui.page.total, None);
        assert_eq!(ui.current().unwrap().id, 1);
    }
    let mut ui = fixture();
    let before = initial_prefix(&mut ui, 31, vec![row(1)]);
    let feed = ui
        .tree
        .iter()
        .position(|source| source.feed == Some(7))
        .unwrap();
    ui.scope(feed);
    assert!(before.load(Ordering::Acquire));
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseFailed {
            snapshot: 31,
            error: "old version".into(),
        }),
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(700)],
            snapshot: Some(32),
            total: Some(1),
            ..Default::default()
        }),
    );
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 31,
            total: 50,
        }),
    ));
    assert_eq!(ui.current().unwrap().id, 700);
    assert_eq!(ui.page.total, Some(1));
}

#[test]
fn search_edit_and_escape_cancel_progressive_requests_without_replacing_the_restored_view() {
    let mut ui = fixture();
    let base = initial_prefix(&mut ui, 51, vec![row(1)]);
    chars(&mut ui, "/日本");
    assert!(base.load(Ordering::Acquire));
    ui.tick(Instant::now() + Duration::from_millis(300));
    let pos = ui
        .pending
        .iter()
        .position(
            |j| matches!(&j.req,Request::List{query,incremental:true,..} if query.contains("日本")),
        )
        .unwrap();
    let old = ui.pending.remove(pos).unwrap();
    let Request::List { cancel, .. } = &old.req else {
        panic!()
    };
    let token = cancel.clone();
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(token.load(Ordering::Acquire));
    assert_eq!(ui.source.query, "is:unread");
    ui.accept(work(
        old,
        Ok(Response::List(Page {
            rows: vec![row(444)],
            snapshot: Some(52),
            building: true,
            ..Default::default()
        })),
    ));
    assert_eq!(ui.current().unwrap().id, 1);
    assert!(
        ui.pending.iter().any(
            |j| matches!(&j.req,Request::List{query,incremental:false,..} if query=="is:unread")
        )
    );
}

#[test]
fn external_updates_refresh_a_progressive_prefix_by_id_without_inserting_new_arrivals() {
    let mut ui = fixture();
    initial_prefix(&mut ui, 61, vec![row(1), row(2), row(3)]);
    ui.index = 1;
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,ids,value,..} if name=="refresh_rows" && value=="61" && ids==&[1,2,3])
    );
    let mut read = row(2);
    read.read = true;
    read.feed = "Changed representative".into();
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(3), row(999), read],
            snapshot: Some(61),
            building: true,
            ..Default::default()
        }),
    );
    assert_eq!(
        ui.page.rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert!(ui.current().unwrap().read);
    assert_eq!(ui.page.total, None);
    assert!(ui.browse_building());
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseFailed {
            snapshot: 61,
            error: "Snapshot storage limit exceeded".into(),
        }),
    ));
    assert_eq!(ui.page.total, None);
    assert!(ui.order_unavailable());
    assert!(
        ui.note
            .as_ref()
            .is_some_and(|(n, _, _)| n.contains("storage limit"))
    );
    chars(&mut ui, "R");
    assert!(matches!(
        &ui.pending[0].req,
        Request::List { reuse: false, .. }
    ));
}

#[test]
fn deep_saved_position_does_not_delay_first_page_and_resume_yields_to_user_navigation() {
    let state = serde_json::json!({"version":1,"offset":300,"article_id":323});
    for manually_move in [false, true] {
        let mut ui = Ui::new(Options {
            ui_state: Some(state.clone()),
            ..Default::default()
        });
        ui.initial_list();
        assert!(matches!(
            &ui.pending[0].req,
            Request::List {
                offset: 0,
                reuse: false,
                ..
            }
        ));
        finish(
            &mut ui,
            Response::List(Page {
                rows: (1..=150).map(row).collect(),
                snapshot: Some(78),
                building: true,
                ..Default::default()
            }),
        );
        assert_eq!(ui.current().unwrap().id, 1);
        if manually_move {
            chars(&mut ui, "j");
        }
        ui.accept(work(
            Job::default(),
            Ok(Response::BrowseReady {
                snapshot: 78,
                total: 400,
            }),
        ));
        if manually_move {
            assert_eq!(ui.current().unwrap().id, 2);
            assert!(ui.pending.is_empty());
        } else {
            assert!(matches!(
                &ui.pending[0].req,
                Request::List {
                    offset: 300,
                    reuse: true,
                    ..
                }
            ));
            finish(
                &mut ui,
                Response::List(Page {
                    rows: (301..=400).map(row).collect(),
                    snapshot: Some(78),
                    total: Some(400),
                    ..Default::default()
                }),
            );
            assert_eq!(ui.current().unwrap().id, 323);
        }
    }
}

#[test]
fn painted_unicode_query_spans_cover_wide_combining_and_emoji_clusters_only_on_matching_rows() {
    use ratatui::style::Modifier;
    let mut ui = fixture();
    let query = "title:c# title:パ title:é title:💻";
    ui.filter = query.into();
    ui.rebuild();
    let title = "Ｃ＃ ﾊﾟ e\u{301} 👩‍💻";
    let mut a = row(1);
    a.title = title.into();
    a.matched = "title".into();
    let mut b = row(2);
    b.title = title.into();
    b.matched = "body".into();
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![a, b],
            total: Some(2),
            snapshot: Some(85),
            ..Default::default()
        }),
    );
    let mut terminal = Terminal::new(TestBackend::new(180, 32)).unwrap();
    terminal.draw(|f| render::render(&mut ui, f)).unwrap();
    let area = ui.view.geo.articles;
    let buf = terminal.backend().buffer();
    let underlined = |y| {
        (area.x..area.right())
            .filter_map(|x| buf.cell((x, y)))
            .filter(|c| c.modifier.contains(Modifier::UNDERLINED))
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
    };
    let marks = underlined(area.y + 1);
    for grapheme in ["Ｃ", "＃", "ﾊﾟ", "e\u{301}", "👩‍💻"] {
        assert!(
            marks.contains(&grapheme),
            "{grapheme:?} missing in {marks:?}"
        );
    }
    assert!(underlined(area.y + 2).is_empty());
}

#[test]
fn progressive_status_is_visible_on_small_terminals_even_with_status_hidden() {
    let mut ui = fixture();
    let src = ui.page.sources.clone();
    ui.rebuild();
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(1)],
            sources: src,
            snapshot: Some(71),
            building: true,
            ..Default::default()
        }),
    );
    ui.view.status = false;
    let mut terminal = Terminal::new(TestBackend::new(46, 11)).unwrap();
    terminal.draw(|f| render::render(&mut ui, f)).unwrap();
    let cells = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..11 {
        for x in 0..46 {
            text.push_str(cells.cell((x, y)).unwrap().symbol());
        }
        text.push('\n');
    }
    assert!(text.contains("Counting articles"), "{text}");
    assert!(text.contains("1/…"), "{text}");
}

#[test]
fn invalid_replacement_keeps_old_prefix_readable_but_cannot_save_old_id_or_bulk_modify() {
    let mut ui = fixture();
    ui.displayed_title = Some("All Unread".into());
    let target = ui.tree.iter().position(|s| s.feed == Some(7)).unwrap();
    ui.scope(target);
    let job = ui.pending.pop_front().unwrap();
    ui.accept(work(
        job,
        Err("Query cancelled before an exact prefix".into()),
    ));
    assert_eq!(ui.current().unwrap().id, 1);
    assert_eq!(ui.source.feed, Some(7));
    assert!(!ui.fetching_list && ui.order_unavailable());
    chars(&mut ui, "a");
    assert!(ui.prefix.is_empty());
    ui.invoke("list_read");
    ui.invoke("all_read");
    assert!(ui.pending.is_empty());
    ui.save_ui_state();
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="ui_state_save" &&
        serde_json::from_str::<serde_json::Value>(value).unwrap()["article_id"].is_null())
    );
    assert_eq!(ui.displayed_title.as_deref(), Some("All Unread"));
}

#[test]
fn invalid_completed_count_and_missing_prefix_token_cannot_unlock_selection() {
    let mut ui = fixture();
    let old = initial_prefix(&mut ui, 90, vec![row(1), row(2)]);
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 90,
            total: 1,
        }),
    ));
    assert!(old.load(Ordering::Acquire));
    assert!(ui.page.total.is_none());
    assert!(ui.order_unavailable());
    assert_eq!(ui.page.rows.len(), 2);
    ui.rebuild();
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(4)],
            building: true,
            ..Default::default()
        }),
    );
    assert!(
        ui.note
            .as_ref()
            .is_some_and(|(n, _, _)| n.contains("Invalid list prefix"))
    );
    assert_eq!(ui.current().unwrap().id, 1);
    assert!(ui.order_unavailable());
}

#[test]
fn reader_escape_leaves_prefix_running_but_ctrl_c_and_teardown_cancel() {
    let mut ui = fixture();
    let token = initial_prefix(&mut ui, 91, vec![row(1)]);
    ui.open_reader();
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(!ui.detail.reader && !token.load(Ordering::Acquire));
    ui.open_reader();
    ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(ui.detail.reader && token.load(Ordering::Acquire));
    while !ui.pending.is_empty() {
        finish(&mut ui, Response::Idle);
    }
    let untouched = initial_prefix(&mut ui, 92, vec![row(2)]);
    assert!(!untouched.load(Ordering::Acquire));
    drop(ui);
    assert!(untouched.load(Ordering::Acquire));
}

#[test]
fn entering_recovery_scrubs_private_state_and_rejects_old_results_until_reloaded() {
    let mut ui = fixture();
    let stopped = initial_prefix(&mut ui, 93, vec![row(1)]);
    let secret = "private account example";
    ui.filter = secret.into();
    ui.history.push(secret.into());
    ui.last_query = secret.into();
    ui.detail.value = Some(Article {
        row: row(1),
        body: secret.into(),
        ..Default::default()
    });
    ui.detail.doc = document::Document::parse(ui.detail.value.as_ref().unwrap(), false);
    let stale = Job {
        req: Request::Article(1),
        serial: ui.preview_serial,
        ..Default::default()
    };
    ui.action_on("copy", vec![], secret);
    ui.accept(work(
        Job::default(),
        Ok(Response::Options(Options {
            recovery: Some("Privacy policy is awaiting commit".into()),
            privacy_held: true,
            ..Default::default()
        })),
    ));
    assert!(stopped.load(Ordering::Acquire));
    assert!(ui.query().contains("unread") && !ui.query().contains(secret));
    assert!(ui.detail.value.is_none() && ui.page.rows.is_empty());
    assert!(ui.history.is_empty() && ui.last_query.is_empty() && ui.pending.is_empty());
    assert!(ui.panel.as_ref().is_some_and(|p| p.kind == "recovery"));
    ui.accept(work(stale, Ok(Response::Article(article(1)))));
    ui.accept(work(
        Job::default(),
        Ok(Response::BrowseReady {
            snapshot: 93,
            total: 99,
        }),
    ));
    assert!(ui.detail.value.is_none() && ui.page.total.is_none());
    assert!(ui.pending.is_empty());
    ui.invoke("feed_search");
    ui.back(false);
    ui.invoke("reload_list");
    assert!(matches!(&ui.pending[0].req,Request::Action{name,..} if name=="reload"));
    finish(&mut ui, Response::Options(Options::default()));
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 0,
            reuse: false,
            ..
        }
    ));
}

#[test]
fn unread_feed_key_waits_for_counts_and_only_follows_latest_intent() {
    for override_move in [false, true] {
        let mut ui = fixture();
        for source in &mut ui.page.sources {
            source.unread = 0;
        }
        ui.page.unread_counts_pending = true;
        ui.page.snapshot = Some(90);
        ui.rebuild_tree();
        chars(&mut ui, "]");
        assert_eq!(ui.pending_feed_switch, Some(false));
        assert!(ui.pending.is_empty());
        assert!(
            ui.note
                .as_ref()
                .is_some_and(|(n, _, _)| n.contains("Counting"))
        );
        if override_move {
            chars(&mut ui, "j");
        }
        ui.accept(work(Job::default(), Ok(Response::Changed)));
        let mut badges = ui.page.clone();
        badges.unread_counts_pending = false;
        badges.sources[0].unread = 12;
        finish(&mut ui, Response::List(badges));
        if override_move {
            assert_eq!(ui.current().unwrap().id, 2);
            assert!(ui.pending.is_empty());
        } else {
            assert!(matches!(
                &ui.pending[0].req,
                Request::List {
                    feed: Some(7),
                    reuse: false,
                    ..
                }
            ));
        }
    }
}

#[test]
fn unread_feed_counts_can_arrive_while_the_progressive_view_is_empty() {
    let mut ui = fixture();
    initial_prefix(&mut ui, 94, vec![]);
    ui.page.unread_counts_pending = true;
    chars(&mut ui, "[");
    ui.accept(work(Job::default(), Ok(Response::Changed)));
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,ids,..} if name=="refresh_rows"&&ids.is_empty())
    );
    let mut badges = ui.page.clone();
    badges.unread_counts_pending = false;
    finish(&mut ui, Response::List(badges));
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            feed: Some(7),
            reuse: false,
            ..
        }
    ));
}

#[test]
fn unread_feed_key_before_first_page_replays_on_real_counts_or_drops_on_error() {
    for outcome in [Some(false), Some(true), None] {
        let mut ui = Ui::new(Options::default());
        ui.list(0, 0, false);
        chars(&mut ui, "]");
        assert_eq!(ui.pending_feed_switch, Some(false));
        assert_eq!(ui.pending.len(), 1);
        if let Some(unread_counts_pending) = outcome {
            let mut page = fixture().page;
            page.unread_counts_pending = unread_counts_pending;
            finish(&mut ui, Response::List(page));
            if unread_counts_pending {
                assert_eq!(ui.pending_feed_switch, Some(false));
                assert!(ui.pending.is_empty());
                let mut badges = ui.page.clone();
                badges.unread_counts_pending = false;
                ui.accept(work(Job::default(), Ok(Response::Changed)));
                finish(&mut ui, Response::List(badges));
            }
            assert!(matches!(
                &ui.pending[0].req,
                Request::List {
                    feed: Some(7),
                    reuse: false,
                    ..
                }
            ));
        } else {
            let job = ui.pending.pop_front().unwrap();
            ui.accept(work(job, Err("Could not read the first page".into())));
            assert!(ui.pending.is_empty());
        }
        assert_eq!(ui.pending_feed_switch, None);
    }
}

#[test]
fn privacy_signal_suppresses_inflight_data_and_stale_options_before_draw() {
    let mut ui = fixture();
    ui.options.privacy_epoch = 17;
    let stale_options = ui.options.clone();
    ui.preview_at = Some(Instant::now());
    ui.tick(Instant::now());
    let old_article = ui.pending.pop_front().unwrap();
    ui.action_on("copy", vec![], "protected clipboard content");
    ui.observe_privacy_epoch(18);
    assert!(ui.options.privacy_held && ui.page.rows.is_empty() && ui.pending.is_empty());
    assert!(ui.dirty && ui.redraw);

    ui.accept(work(old_article, Ok(Response::Article(article(1)))));
    ui.accept(work(Job::default(), Err("stale protected payload".into())));
    ui.accept(work(Job::default(), Ok(Response::Options(stale_options))));
    assert!(ui.options.privacy_held && ui.detail.value.is_none() && ui.note.is_none());
    assert!(ui.pending.is_empty());

    let current = Options {
        privacy_epoch: 18,
        ..Default::default()
    };
    ui.accept(work(Job::default(), Ok(Response::Options(current))));
    assert!(!ui.options.privacy_held && ui.panel.is_none());
    assert!(ui.page.rows.is_empty());
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 0,
            reuse: false,
            ..
        }
    ));
}

#[test]
fn a_privacy_commit_between_polls_reloads_without_exposing_the_old_view() {
    let mut ui = fixture();
    let token = initial_prefix(&mut ui, 111, vec![row(1)]);
    ui.detail.value = Some(Article {
        row: row(1),
        body: "previous restricted body".into(),
        ..Default::default()
    });
    ui.action_on("copy", vec![], "previous restricted body");
    ui.accept(work(
        Job::default(),
        Ok(Response::Options(Options {
            privacy_epoch: 1,
            privacy_held: false,
            ..Default::default()
        })),
    ));
    assert!(token.load(Ordering::Acquire));
    assert!(ui.detail.value.is_none() && ui.current().is_none());
    assert!(ui.panel.is_none());
    assert_eq!(ui.pending.len(), 1);
    assert!(matches!(
        &ui.pending[0].req,
        Request::List {
            offset: 0,
            reuse: false,
            ..
        }
    ));
    finish(
        &mut ui,
        Response::List(Page {
            rows: vec![row(44)],
            snapshot: Some(112),
            total: Some(1),
            ..Default::default()
        }),
    );
    assert_eq!(ui.current().unwrap().id, 44);
}

#[test]
fn phase5_cancelled_command_never_replays_or_clears_the_filtered_selection() {
    let mut ui = fixture();
    let page = ui.page.clone();
    chars(&mut ui, "/title:stable");
    ui.key(KeyEvent::from(KeyCode::Enter));
    finish(&mut ui, Response::List(page));
    chars(&mut ui, "vj");
    assert_eq!(ui.selected_count(), 2);

    chars(&mut ui, ":read");
    ui.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(ui.prompt.is_none() && ui.confirm.is_none());
    assert!(ui.pending.is_empty());
    assert_eq!(ui.query(), "(is:unread) (title:stable)");
    assert_eq!(ui.ids(), vec![1, 2]);
    assert_eq!(ui.current().unwrap().id, 2);
    assert!(!ui.current().unwrap().read);

    ui.invoke("search");
    chars(&mut ui, "draft");
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.query(), "(is:unread) (title:stable)");
    assert_eq!(ui.history, ["title:stable"]);
    assert!(
        matches!(&ui.pending[0].req, Request::List { query, incremental: false, .. }
        if query == "(is:unread) (title:stable)")
    );
}

#[test]
fn phase5_rejected_setting_keeps_live_layout_and_cannot_replay_confirmation() {
    let mut ui = fixture();
    let was_stacked = matches!(ui.view.mode, Mode::Stacked);
    let id = ui.current().unwrap().id;
    let edit = r#"ui.layout.mode="stacked""#;
    ui.invoke(&format!("config_set {edit}"));

    assert!(ui.confirm.is_none() && ui.prompt.is_none());
    let save = ui.pending.pop_front().unwrap();
    assert!(
        matches!(&save.req, Request::Action { name, value, .. } if name == "config_set" && value == edit)
    );
    ui.accept(work(save, Err("Settings not applied".into())));
    assert_eq!(matches!(ui.view.mode, Mode::Stacked), was_stacked);
    assert_eq!(ui.current().unwrap().id, id);
    assert!(
        ui.note
            .as_ref()
            .is_some_and(|(text, _, error)| text == "Settings not applied" && *error)
    );

    ui.invoke("config_set");
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert!(ui.confirm.is_none() && ui.pending.is_empty());
    assert_eq!(matches!(ui.view.mode, Mode::Stacked), was_stacked);
}

#[test]
fn phase5_repeated_generation_change_does_not_draw_stale_reply_or_error() {
    let mut ui = fixture();
    ui.options.privacy_epoch = 18;
    ui.observe_privacy_epoch(19);
    ui.observe_privacy_epoch(20);
    // The event loop has flushed the privacy-safe frame.
    ui.dirty = false;
    ui.redraw = false;
    let middle = Options {
        privacy_epoch: 19,
        ..Default::default()
    };
    ui.accept(work(Job::default(), Ok(Response::Options(middle))));
    ui.accept(work(
        Job::default(),
        Err("old detail must not appear".into()),
    ));
    assert!(!ui.dirty && !ui.redraw && ui.note.is_none());
    assert!(ui.pending.is_empty() && ui.current().is_none() && ui.options.privacy_held);

    let final_options = Options {
        privacy_epoch: 20,
        ..Default::default()
    };
    ui.accept(work(Job::default(), Ok(Response::Options(final_options))));
    assert!(ui.redraw && !ui.options.privacy_held);
    assert!(matches!(
        &ui.pending[0].req,
        Request::List { reuse: false, .. }
    ));
}

#[test]
fn phase5_search_completion_respects_the_paste_limit_in_utf8_bytes() {
    let mut ui = fixture();
    chars(&mut ui, "/");
    let text = format!("{} tit", "界".repeat(21_844));
    assert_eq!(text.len(), 65_536);
    apply_event(&mut ui, Event::Paste(text.clone()), None);
    let prompt = ui.prompt.as_ref().unwrap();
    assert_eq!(prompt.editor.value, text);
    assert_eq!(prompt.items, ["title:"]);
    apply_event(&mut ui, Event::Paste("界".into()), None);
    ui.key(KeyEvent::from(KeyCode::Tab));
    let editor = &ui.prompt.as_ref().unwrap().editor;
    assert_eq!(
        editor.value.len(),
        65_536,
        "completion must not bypass the byte limit"
    );
    assert_eq!(editor.pos, text.len());
    assert!(editor.value.ends_with(" tit"));

    ui.key(KeyEvent::from(KeyCode::Home));
    ui.key(KeyEvent::from(KeyCode::Delete)); // create room without splitting 界
    ui.key(KeyEvent::from(KeyCode::End));
    ui.key(KeyEvent::from(KeyCode::Tab));
    let editor = &ui.prompt.as_ref().unwrap().editor;
    assert_eq!(editor.value.len(), 65_536);
    assert!(editor.value.ends_with(" title:"));
}

#[test]
fn replacing_reader_document_invalidates_old_rows() {
    let mut ui = fixture();
    chars(&mut ui, "j");
    ui.tick(Instant::now() + Duration::from_millis(110));
    let d = &mut ui.detail;
    d.doc = document::Document::parse(&article(2), false);
    d.layout.ensure(&d.doc, 40, 30);
    finish(
        &mut ui,
        Response::Article(Article {
            body: "new".into(),
            ..article(2)
        }),
    );
    assert_eq!(ui.detail.layout.len(), 0);
}

#[test]
fn reader_widgets_render_and_reflow() {
    let mut ui = fixture();
    let a=Article{body:"<h1>Heading</h1><blockquote>Quote</blockquote><ol start='8'><li>Eight</li></ol><pre><code class='language-rust'>let foo = 1;</code></pre><table><tr><th>Key</th><th>Value</th></tr><tr><td>One</td><td>Two</td></tr></table>".into(),..article(1)};
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    let mut t = Terminal::new(TestBackend::new(80, 40)).unwrap();
    t.draw(|f| render::render(&mut ui, f)).unwrap();
    let buf = t.backend().buffer();
    let text = buf.content().iter().map(|c| c.symbol()).collect::<String>();
    for token in [
        "Heading",
        "━━",
        "│ Quote",
        "8. Eight",
        "╭ rust",
        "let foo",
        "╰─",
        "Key",
        "Value",
        "One",
        "Two",
    ] {
        assert!(text.contains(token), "{token}: {text}")
    }
    for w in [35, 60, 100] {
        paint(&mut ui, w, 12);
        ui.scroll(4);
        paint(&mut ui, w, 12)
    }
}

#[test]
fn reader_link_words_share_one_destination_and_copy() {
    let a = Article {
        body: "<a href='https://example.org'>two words</a>".into(),
        ..article(1)
    };
    let d = document::Document::parse(&a, false);
    assert_eq!(d.text(), "[two words](https://example.org/)");
    let mut l = document::Layout::default();
    l.ensure(&d, 40, 10);
    assert_eq!(l.link_at(&d, (0, 3), 0), Some(1));
}

#[test]
fn reader_click_opens_same_link_but_drag_does_not() {
    let mut ui = fixture();
    let a = Article {
        body: "<blockquote><a href='https://example.org'>two words</a></blockquote>".into(),
        ..article(1)
    };
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    paint(&mut ui, 80, 24);
    let r = ui.view.geo.body;
    let mouse = |kind, dx| MouseEvent {
        kind,
        column: r.x + dx,
        row: r.y,
        modifiers: KeyModifiers::NONE,
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    ui.mouse(mouse(down, 2));
    ui.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 4));
    ui.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 2));
    ui.mouse(mouse(up, 2));
    assert!(ui.pending.is_empty());
    ui.mouse(mouse(down, 2));
    ui.mouse(mouse(up, 0));
    assert!(ui.pending.is_empty());
    ui.detail.selection = Some(((0, 2), (0, 4)));
    ui.mouse(mouse(down, 2));
    ui.mouse(mouse(up, 6));
    assert!(
        matches!(&ui.pending.front().map(|j|&j.req),Some(Request::Action{name,value,..}) if name=="open_url"&&value=="https://example.org/")
    );
    assert_eq!(ui.detail.selection, Some(((0, 2), (0, 4))));
}

#[test]
#[ignore = "opt-in reader measurements with a synthetic document and TestBackend"]
fn reader_widget_timings() {
    let section = "<h2>Reader</h2><p>日本語と English <a href='https://example.org/'>リンク</a> 👩‍💻</p><ul><li>first</li><li>second</li></ul><blockquote>quote</blockquote><pre>fn main() {}</pre><table><tr><th>Key</th><th>Value</th></tr><tr><td>1</td><td>長い値</td></tr></table>";
    let article = Article {
        body: section.repeat(102400 / section.len()),
        ..article(1)
    };
    let mut ui = fixture();
    ui.detail.reader = true;
    ui.detail.value = Some(article.clone());
    let mut t = Terminal::new(TestBackend::new(100, 32)).unwrap();
    let mut samples = [Vec::new(), Vec::new(), Vec::new()];
    for i in 0..25 {
        let start = Instant::now();
        ui.detail.doc = document::Document::parse(&article, false);
        ui.detail.layout = Default::default();
        ui.detail.top = 0;
        let parsed = start.elapsed();
        t.draw(|f| render::render(&mut ui, f)).unwrap();
        let first = start.elapsed();
        assert!(ui.detail.layout.len() < 100);
        let scroll = Instant::now();
        ui.scroll(3);
        t.draw(|f| render::render(&mut ui, f)).unwrap();
        let moved = scroll.elapsed();
        if i >= 5 {
            for (group, duration) in samples.iter_mut().zip([parsed, first, moved]) {
                group.push(duration.as_secs_f64() * 1000.);
            }
        }
    }
    for (name, mut times) in ["parse", "parse+draw", "scroll+draw"]
        .into_iter()
        .zip(samples)
    {
        times.sort_by(f64::total_cmp);
        println!(
            "{name} ({} bytes) p50={:.3} p95={:.3} max={:.3} ms",
            article.body.len(),
            times[9],
            times[18],
            times[19]
        );
    }
}

#[test]
fn placement_uses_input_and_back_preserves_url() {
    let mut ui = fixture();
    ui.invoke("feed_add");
    chars(&mut ui, "https://example.test/rss");
    ui.submit();
    finish(
        &mut ui,
        Response::Panel {
            title: "Available feeds".into(),
            lines: vec!["https://example.test/rss".into()],
        },
    );
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(
        ui.prompt.as_ref().unwrap().editor.value,
        "https://example.test/rss"
    );
    ui.submit();
    finish(
        &mut ui,
        Response::Panel {
            title: "Available feeds".into(),
            lines: vec!["https://example.test/rss".into()],
        },
    );
    chars(&mut ui, "News/Rust/");
    ui.submit();
    assert!(ui.confirm.is_none());
    assert!(
        matches!(&ui.pending[0].req,Request::Action{name,value,..} if name=="feed_add" && serde_json::from_str::<serde_json::Value>(value).unwrap()["folder"]=="News/Rust")
    );
}

#[test]
fn reader_styles_prefer_specific_over_common() {
    let mut ui = fixture();
    ui.options.theme = serde_json::json!({"styles":{"border":{"fg":"red"},"code_fence":{"fg":"blue"},"subdued":{"fg":"green"},"preview_metadata":{"fg":"yellow"}}});
    let look = crate::render::Look::new(&ui.options);
    assert_eq!(look.border, look.continuation);
    assert_ne!(look.code_fence, look.border);
    assert_ne!(look.metadata, look.subdued);
}

#[test]
fn folder_delete_defaults_to_no_and_never_targets_a_background_feed() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    ui.tree = vec![Source {
        title: "Rust".into(),
        query: "folder:Rust".into(),
        ..Source::default()
    }];
    ui.nav = 0;
    chars(&mut ui, "fd");
    let (label, action) = ui.confirm.as_ref().unwrap();
    assert!(label.contains("Rust"));
    assert_eq!(action.name, "folder_remove");
    assert_eq!(action.value, "Rust");
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(ui.pending.is_empty());
}

#[test]
fn prefix_help_consumes_the_pending_sequence() {
    let mut ui = fixture();
    ui.options.guide_delay = Duration::ZERO;
    chars(&mut ui, "f");
    paint(&mut ui, 40, 12);
    chars(&mut ui, "?");
    assert!(ui.prefix.is_empty());
    assert_eq!(ui.panel.as_ref().unwrap().kind, "help");
}

#[test]
fn removal_returns_to_surviving_parent_without_opening_it() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    ui.nav = ui.tree.iter().position(|s| s.feed == Some(7)).unwrap();
    ui.page.sources[0].feed = Some(8);
    ui.rebuild_tree();
    assert_eq!(ui.tree[ui.nav].title, "News");
    assert!(ui.scope_at.is_none());
    assert!(ui.pending.is_empty());
}

#[test]
fn committed_placement_reveals_empty_feed_and_switches_articles() {
    let mut ui = fixture();
    ui.action("feed_add", "{}");
    finish(&mut ui, Response::FeedPlaced(42));
    ui.view.show_empty = false;
    ui.collapsed.insert(vec!["New".into()]);
    ui.collapsed.insert(vec!["New".into(), "Nested".into()]);
    ui.page.sources.push(Source {
        feed: Some(42),
        path: vec!["New".into(), "Nested".into()],
        title: "New feed".into(),
        ..Source::default()
    });
    ui.rebuild_tree();
    assert_eq!(ui.source_feed(), Some(42));
    assert_eq!(ui.source.feed, Some(42));
    assert!(ui.current().is_none());
    assert!(ui.scope_at.is_none());
}

#[test]
fn editing_subscription_details_focuses_the_original_subscription() {
    let mut ui = fixture();
    ui.view.focus = Focus::Articles;
    ui.panel = Some(Panel {
        kind: "feed_settings".into(),
        target: Some(Action {
            name: "feed_settings".into(),
            feed: Some(7),
            ids: vec![],
            value: String::new(),
        }),
        ..Default::default()
    });
    chars(&mut ui, "e");
    assert_eq!(ui.source_feed(), Some(7));
    assert_eq!(ui.prompt.as_ref().unwrap().command, "feed_set");
    chars(&mut ui, "stale_after=inherit");
    ui.submit();
    assert!(
        matches!(&ui.pending.pop_front().unwrap().req,Request::Action{name,feed:Some(7),..} if name=="feed_set")
    );
    ui.rebuild_tree();
    chars(&mut ui, "fs");
    assert!(
        matches!(&ui.pending.pop_front().unwrap().req,Request::Action{name,feed:Some(7),..} if name=="feed_settings")
    );
}

#[test]
fn palette_merges_simple_aliases_and_keeps_argument_actions() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"commands":{"aliases":{"favorite":{"command":"star"},"triage":[{"command":"star"},{"command":"move_next"}]}}});
    ui.invoke("palette");
    chars(&mut ui, "favorite");
    let p = ui.prompt.as_ref().unwrap();
    assert_eq!(p.items.len(), 1);
    assert!(p.items[0].starts_with("star"));
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.invoke("palette");
    chars(&mut ui, "triage");
    assert!(ui.prompt.unwrap().items[0].contains("star → move_next"));
}

#[test]
fn custom_shortcuts_and_state_labels_drive_the_footer() {
    let mut ui = fixture();
    ui.options.keymap = serde_json::json!({"articles":{"Alt+m":"toggle_read"}});
    ui.key_tables = keys::Tables::new(&ui.options);
    ui.page.rows[0].read = true;
    let mut term = Terminal::new(TestBackend::new(160, 32)).unwrap();
    term.draw(|f| render::render(&mut ui, f)).unwrap();
    let cells: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(cells.contains("Alt+m Mark unread"));
}

#[test]
fn duplicate_subscription_offers_navigation_before_placement() {
    let mut ui = fixture();
    ui.invoke("feed_add https://example.test/rss");
    assert!(ui.prompt.is_none());
    finish(
        &mut ui,
        Response::Panel {
            title: "Already subscribed".into(),
            lines: vec!["42 Example".into()],
        },
    );
    assert_eq!(ui.panel.as_ref().unwrap().kind, "feed_search");
    assert!(ui.prompt.is_none());
}
#[test]
fn automatic_tree_updates_keep_column_until_reload() {
    let mut ui = fixture();
    ui.page.sources.push(Source {
        feed: Some(98),
        title: "Example".into(),
        ..Default::default()
    });
    ui.rebuild_tree();
    let width = ui.feed_width;
    ui.page.sources.last_mut().unwrap().title = "a".repeat(width + 10);
    ui.rebuild_tree();
    assert_eq!(ui.feed_width, width);
    ui.rebuild();
    ui.rebuild_tree();
    assert_eq!(ui.feed_width, width + 10);
}

#[test]
fn command_search_combines_description_and_label() {
    let mut ui = fixture();
    ui.invoke("palette");
    chars(&mut ui, "subscribe rss");
    assert!(
        ui.prompt
            .unwrap()
            .items
            .iter()
            .any(|v| v.starts_with("feed_add "))
    );
}
#[test]
fn short_reader_and_table_link_use_visible_body() {
    let mut ui = fixture();
    let a = Article {
        body:
            "<table><tr><td><a href='https://example.org'>words</a></td><td>text</td></tr></table>"
                .into(),
        ..article(1)
    };
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    for h in 6..=10 {
        paint(&mut ui, 40, h);
        assert_eq!(
            ui.view.geo.body.height.min(3),
            ui.view.geo.content.height.saturating_sub(1).min(3),
            "height {h}"
        );
    }
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| render::render(&mut ui, f)).unwrap();
    let (column, row) = (0..24)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .find(|&p| term.backend().buffer()[p].symbol() == "w" && p.1 >= ui.view.geo.body.y)
        .unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        ui.mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(
        matches!(ui.pending.front().map(|j|&j.req),Some(Request::Action{name,value,..}) if name=="open_url"&&value=="https://example.org/")
    );
}

#[test]
fn footer_shows_reload_and_ignores_multi_step_custom_macro_for_representative() {
    let mut ui = fixture();
    ui.options.keymap = serde_json::json!({
        "articles": {
            "Alt+r": [{"command": "toggle_read"}, {"command": "move_next"}]
        }
    });
    ui.key_tables = keys::Tables::new(&ui.options);
    let mut term = Terminal::new(TestBackend::new(160, 32)).unwrap();
    term.draw(|f| render::render(&mut ui, f)).unwrap();
    let cells: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(cells.contains("R Reload"), "{cells}");
    assert!(cells.contains("m Mark read"), "{cells}");
    assert!(!cells.contains("Alt+r Mark read"), "{cells}");
}

#[test]
fn help_lists_conditions_and_reader_overrides() {
    let mut ui = fixture();
    ui.invoke("help");
    let panel = ui.panel.as_ref().unwrap();
    assert_eq!(panel.kind, "help");
    assert!(
        panel
            .lines
            .iter()
            .any(|l| l.contains("toggle_read") && l.contains("Articles, Preview, or Reader"))
    );
    assert!(
        panel
            .lines
            .iter()
            .any(|l| l.contains("open_next_reader") && l.contains("Reader"))
    );
}

#[test]
fn nested_aliases_and_open_url_continuation_respect_focus_and_errors() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({
        "commands": {
            "aliases": {
                "inner": "toggle_read",
                "outer": "inner",
                "open_then_next": [{"command": "open"}, {"command": "move_next"}]
            }
        }
    });
    ui.view.focus = Focus::Feeds;
    assert_eq!(ui.blocked("outer"), Some("Focus Articles or Preview"));
    assert!(!ui.invoke_bindings(vec!["outer".into(), "quit".into()]));
    assert!(ui.confirm.is_none());

    ui.view.focus = Focus::Articles;
    ui.options.read_only = true;
    ui.detail.value = Some(article(1));
    ui.pending.clear();
    ui.invoke("open_then_next");
    let first = ui.pending.pop_front().unwrap();
    assert!(matches!(&first.req, Request::Action { name, .. } if name == "open_url"));
    ui.accept(work(first, Ok(Response::Idle)));
    assert_eq!(ui.current().unwrap().id, 2);
}

#[test]
fn context_menu_handles_folders_and_never_opens_empty_for_builtins() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    ui.nav = 0; // All Unread (built-in)
    ui.show_context_menu();
    assert!(ui.panel.is_none());
    assert!(ui.note.is_some());

    let folder_idx = ui
        .tree
        .iter()
        .position(|s| s.query.starts_with("folder:"))
        .unwrap();
    ui.nav = folder_idx;
    ui.show_context_menu();
    let panel = ui.panel.as_ref().unwrap();
    assert_eq!(panel.kind, "context_menu");
    assert!(panel.lines.iter().any(|l| l.contains("Rename folder")));
    assert!(panel.lines.iter().any(|l| l.contains("Delete folder")));
}

#[test]
fn import_and_rule_previews_commit_directly_without_double_confirmation() {
    let mut ui = fixture();
    for (kind, expected_action) in [("import_preview", "import"), ("rule_test", "rule_apply")] {
        ui.pending.clear();
        ui.confirm = None;
        ui.panel = Some(Panel {
            kind: kind.into(),
            title: "Preview".into(),
            value: "data".into(),
            lines: vec!["1 change".into()],
            ..Default::default()
        });
        ui.key(KeyEvent::from(KeyCode::Enter));
        assert!(ui.confirm.is_none(), "{kind} must not double-confirm");
        assert!(
            matches!(ui.pending.front().map(|j| &j.req), Some(Request::Action { name, .. }) if name == expected_action),
            "{kind} should dispatch {expected_action}"
        );
    }
}

#[test]
fn feed_add_handles_single_candidate_restore_duplicate_and_changed_choices() {
    let mut ui = fixture();
    ui.action(
        "feed_discover",
        r#"{"url":"https://site.test/","auth":null}"#,
    );
    finish(
        &mut ui,
        Response::Panel {
            title: "Restore subscription".into(),
            lines: vec!["OldFolder".into(), "https://site.test/rss.xml".into()],
        },
    );
    let p = ui.prompt.as_ref().unwrap();
    assert_eq!(p.command, "feed_folder");
    assert_eq!(p.editor.value, "OldFolder");
    assert_eq!(p.payload["candidate"], 1);
    assert_eq!(p.payload["expected_candidate"], "https://site.test/rss.xml");

    ui.submit();
    let add_job = ui.pending.pop_front().unwrap();
    ui.accept(work(
        add_job,
        Err("Feed choices changed. Discover feeds again.".into()),
    ));
    let retry = ui.prompt.as_ref().unwrap();
    assert_eq!(retry.command, "feed_add");
    assert!(retry.payload["candidate"].is_null());
    assert!(retry.payload["expected_candidate"].is_null());

    // Duplicate returned at add stage jumps to existing feed and expands its ancestors.
    ui.prompt = None;
    ui.collapsed.insert(vec!["News".into()]);
    ui.rebuild_tree();
    assert!(!ui.tree.iter().any(|s| s.feed == Some(7)));
    ui.action("feed_add", r#"{"url":"https://example.test/rss"}"#);
    finish(
        &mut ui,
        Response::Panel {
            title: "Already subscribed".into(),
            lines: vec!["7 Feed".into()],
        },
    );
    assert_eq!(ui.panel.as_ref().unwrap().kind, "feed_search");
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(ui.tree.iter().any(|s| s.feed == Some(7)));
    assert_eq!(ui.source.feed, Some(7));
}

#[test]
fn folder_remove_command_and_last_feed_fallback_to_all_unread() {
    let mut ui = fixture();
    ui.view.focus = Focus::Feeds;
    let feed_idx = ui.tree.iter().position(|s| s.feed == Some(7)).unwrap();
    ui.nav = feed_idx;
    assert_eq!(ui.blocked("folder_remove"), Some("Select a folder"));

    let folder_idx = ui
        .tree
        .iter()
        .position(|s| s.query.starts_with("folder:"))
        .unwrap();
    ui.nav = folder_idx;
    assert!(ui.blocked("folder_remove").is_none());
    assert!(ui.invoke("folder_remove"));
    let (_, action) = ui.confirm.as_ref().unwrap();
    assert_eq!(action.name, "folder_remove");
    assert_eq!(action.value, "News");

    // Deleting the last remaining subscription/folder falls back to All Unread (index 0)
    // even when the article scope was Starred.
    ui.confirm = None;
    ui.source = state::builtins()[2].clone();
    ui.nav = feed_idx;
    ui.page.sources.clear();
    ui.rebuild_tree();
    assert_eq!(ui.nav, 0);
    assert_eq!(ui.tree[ui.nav].title, "All Unread");
}

#[test]
fn command_search_covers_all_commands_args_and_excludes_disabled_reason_from_highlight() {
    let mut ui = fixture();
    ui.invoke("palette");
    let all = ui.prompt.as_ref().unwrap().items.clone();
    for item in &all {
        let parts: Vec<_> = item.split("   · ").collect();
        assert!(
            parts.len() >= 3,
            "expected name, label, and description for {item}"
        );
    }
    ui.key(KeyEvent::from(KeyCode::Esc));

    // `:` with arguments keeps exact command suggested and executes with trimmed args.
    ui.invoke("command");
    chars(&mut ui, "feed_add   https://example.org/rss");
    let p = ui.prompt.as_ref().unwrap();
    assert!(
        p.items.first().is_some_and(|s| s.starts_with("feed_add ")),
        "{:?}",
        p.items
    );
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert!(
        matches!(&ui.pending.back().unwrap().req,Request::Action{name,value,..} if name=="feed_discover" && serde_json::from_str::<serde_json::Value>(value).unwrap()["url"]=="https://example.org/rss")
    );

    // Highlighting never marks text inside a disabled reason bracket.
    ui.prompt = None;
    ui.view.focus = Focus::Feeds;
    ui.invoke("palette");
    chars(&mut ui, "toggle_read");
    let item = &ui.prompt.as_ref().unwrap().items[0];
    assert!(item.ends_with("[Focus Articles or Preview]"), "{item}");
}

#[test]
fn feed_column_uses_folder_scope_and_degrades_monotonically_without_reappearing() {
    let mut ui = fixture();
    ui.page.sources = vec![
        Source {
            feed: Some(1),
            title: "Go".into(),
            path: vec!["Short".into()],
            ..Default::default()
        },
        Source {
            feed: Some(2),
            title: "Extremely Long Subscription Title".into(),
            path: vec!["Long".into()],
            ..Default::default()
        },
    ];
    ui.source = Source {
        title: "Short".into(),
        query: "folder:\"Short\"".into(),
        ..Default::default()
    };
    ui.feed_width = 0;
    ui.rebuild_tree();
    assert_eq!(ui.feed_width, 2);

    // Monotonic narrow degradation: once date disappears, feed stays hidden too.
    ui.source = state::builtins()[0].clone();
    ui.feed_width = 0;
    ui.rebuild_tree();
    ui.page.rows[0].feed = "FeedNameHere".into();
    ui.view.mode = Mode::Single;
    ui.view.focus = Focus::Articles;
    let mut saw_feed = false;
    let mut feed_hidden = false;
    let mut date_hidden = false;
    for width in (26..=65).rev() {
        let mut term = Terminal::new(TestBackend::new(width, 10)).unwrap();
        term.draw(|f| render::render(&mut ui, f)).unwrap();
        let row1: String = (0..width)
            .map(|x| term.backend().buffer()[(x, 1)].symbol())
            .collect();
        let has_feed = row1.contains('F') || row1.contains('…');
        let has_date = row1.contains("2023-");
        if has_feed {
            assert!(
                !feed_hidden && has_date,
                "feed reappeared at width {width}: {row1:?}"
            );
            saw_feed = true;
        } else if saw_feed {
            feed_hidden = true;
        }
        if !has_date {
            assert!(
                !has_feed,
                "feed visible without date at width {width}: {row1:?}"
            );
            date_hidden = true;
        } else {
            assert!(!date_hidden, "date reappeared at width {width}: {row1:?}");
        }
    }
    assert!(saw_feed && feed_hidden && date_hidden);
}

#[test]
fn reader_date_fallbacks_theme_inheritance_and_horizontal_scroll_link_reset() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"ui":{"datetime":{"timezone":"UTC"}}});
    ui.view.look = render::Look::new(&ui.options);
    ui.detail.reader = true;
    let mut a = article(1);
    a.row.title = "Short".into();
    a.row.published = Some(1_766_052_000_000); // 2025-12-18 10:00:00 UTC
    a.row.fetched = 1_766_053_800_000; // 2025-12-18 10:30:00 UTC
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a.clone());

    let line_at = |ui: &mut Ui, w: u16| -> String {
        let mut term = Terminal::new(TestBackend::new(w, 12)).unwrap();
        term.draw(|f| render::render(ui, f)).unwrap();
        (0..w)
            .map(|x| term.backend().buffer()[(x, 2)].symbol())
            .collect()
    };
    assert!(line_at(&mut ui, 90).contains("Published "));
    assert!(line_at(&mut ui, 59).contains("Pub "));
    assert!(line_at(&mut ui, 34).contains("12/18 10:00 · 12/18 10:30"));
    assert!(line_at(&mut ui, 18).contains("12/18 · 12/18"));
    assert!(line_at(&mut ui, 10).contains("12/18"));

    // Fetched-only preserves Fetch label as long as width permits.
    a.row.published = None;
    ui.detail.value = Some(a.clone());
    assert!(line_at(&mut ui, 50).contains("Fetched "));
    assert!(line_at(&mut ui, 22).contains("Fetch 12/18 10:30"));
    assert!(line_at(&mut ui, 15).contains("Fetch 12/18"));

    // Explicit article_detail keeps labels.
    ui.options.config =
        serde_json::json!({"ui":{"datetime":{"timezone":"UTC","article_detail":"%Y/%m/%d %H:%M"}}});
    ui.view.look = render::Look::new(&ui.options);
    a.row.published = Some(1_766_052_000_000);
    ui.detail.value = Some(a);
    let custom_line = line_at(&mut ui, 60);
    assert!(custom_line.contains("2025/12/18 10:00 · Fetched 2025/12/18 10:30"));
    assert!(custom_line.contains("Published"));

    // Theme: monochrome dims metadata; custom theme without accent keeps inherited table_header.
    let mono = render::Look::new(&Options {
        config: serde_json::json!({"ui":{"theme":"monochrome"}}),
        ..Default::default()
    });
    assert_ne!(mono.metadata, mono.subdued);

    // Horizontal scroll clears any pending pressed link.
    ui.detail.pressed_link = Some(((0, 0), 1));
    ui.invoke("code_right");
    assert!(ui.detail.pressed_link.is_none());
}

#[test]
fn url_tab_selects_auth_and_401_preserves_url() {
    let mut ui = fixture();
    ui.options.config = serde_json::json!({"auth":{"work":{}}});
    ui.invoke("feed_add");
    chars(&mut ui, "https://site.test/");
    ui.key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(ui.prompt.as_ref().unwrap().command, "feed_auth");
    ui.key(KeyEvent::from(KeyCode::Down));
    ui.submit();
    let job = ui.pending.pop_front().unwrap();
    assert!(
        matches!(&job.req,Request::Action{name,value,..} if name=="feed_discover" && serde_json::from_str::<serde_json::Value>(value).unwrap()["auth"]=="work")
    );
    ui.accept(work(job, Err("No usable feed (HTTP 401).".into())));
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "work");
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(
        ui.prompt.as_ref().unwrap().editor.value,
        "https://site.test/"
    );
}

#[test]
fn multiple_candidates_restore_only_the_selected_folder() {
    let mut ui = fixture();
    ui.invoke("feed_add https://site.test/");
    finish(
        &mut ui,
        Response::FeedChoices(vec![
            ("https://site.test/a".into(), None),
            ("https://site.test/b".into(), Some("Old/Tech".into())),
        ]),
    );
    ui.key(KeyEvent::from(KeyCode::Down));
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "Old/Tech");
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.key(KeyEvent::from(KeyCode::Up));
    ui.key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.prompt.as_ref().unwrap().editor.value, "");
    ui.key(KeyEvent::from(KeyCode::Esc));
    ui.key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(
        ui.prompt.as_ref().unwrap().editor.value,
        "https://site.test/"
    );
}

#[test]
fn pointer_list_steps_and_selection_anchor() {
    let mut ui = fixture();
    paint(&mut ui, 140, 30);
    let a = ui.view.geo.articles;
    let event = |kind, row, modifiers| MouseEvent {
        kind,
        column: a.x + 2,
        row: a.y + 1 + row,
        modifiers,
    };
    ui.mouse(event(MouseEventKind::ScrollDown, 0, KeyModifiers::NONE));
    assert_eq!(ui.index, 1);
    for (row, m) in [
        (1, KeyModifiers::NONE),
        (3, KeyModifiers::CONTROL),
        (5, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
    ] {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            ui.mouse(event(kind, row, m));
        }
    }
    assert_eq!(ui.selected_count(), 4);
}

#[test]
fn reader_links_heading_and_scroll_track_follow_rendered_cells() {
    let mut ui = fixture();
    let a = Article {
        url: "https://example.org/articles/a-long-slug-more-than-one-line".into(),
        body: format!("<h2>Heading</h2><p>{}</p>", "line<br>".repeat(90)),
        ..article(1)
    };
    ui.detail.doc = document::Document::parse(&a, false);
    ui.detail.value = Some(a);
    ui.detail.reader = true;
    let mut term = Terminal::new(TestBackend::new(40, 20)).unwrap();
    term.draw(|f| render::render(&mut ui, f)).unwrap();
    let g = ui.view.geo;
    let buf = term.backend().buffer();
    assert_eq!(buf[(g.body.x, g.body.y)].symbol(), "#");
    assert_eq!(buf[(g.body.x + 1, g.body.y)].symbol(), "#");
    assert_eq!(buf[(g.body.right() - 1, g.body.y + 1)].symbol(), " ");
    assert_eq!(buf[(g.body.right() - 2, g.body.y + 1)].symbol(), "─");
    assert_eq!(ui.detail.layout.copy(&ui.detail.doc, 0, 0), "Heading");
    assert_eq!(buf[(g.url.right() - 1, g.url.y)].symbol(), "…");
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    assert!(!g.thumb.is_empty());
    ui.mouse(event(down, g.thumb.x, g.thumb.y));
    ui.mouse(event(
        MouseEventKind::Drag(MouseButton::Left),
        0,
        g.body.bottom(),
    ));
    ui.mouse(event(up, 0, g.body.bottom()));
    assert_eq!(
        ui.detail.top,
        ui.detail.layout.len() - g.body.height as usize
    );
    for kind in [down, up] {
        ui.mouse(event(kind, g.url.right() - 1, g.url.y));
    }
    assert!(
        matches!(&ui.pending.front().unwrap().req,Request::Action{name,ids,..} if name=="open" && ids==&[1])
    );
}

#[test]
fn image_click_prioritizes_enclosing_link() {
    for (html, expected) in [
        ("<img src='/photo'>", "photo"),
        ("<a href='/page'><img src='/photo'></a>", "page"),
        (
            "<a href='javascript:void(0)'><img src='/photo'></a>",
            "photo",
        ),
    ] {
        let mut ui = fixture();
        let a = Article {
            url: "https://example.org/".into(),
            body: html.into(),
            ..article(1)
        };
        ui.detail.doc = document::Document::parse(&a, false);
        ui.detail.value = Some(a);
        ui.detail.reader = true;
        paint(&mut ui, 80, 24);
        let r = ui.view.geo.body;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            ui.mouse(MouseEvent {
                kind,
                column: r.x + 3,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            });
        }
        assert!(
            matches!(&ui.pending.front().unwrap().req,Request::Action{name,value,..} if name=="open_url" && value==&format!("https://example.org/{expected}"))
        );
    }
}

#[test]
fn sidebar_aligns_grouped_totals_and_divider_hover_only_invalidates_on_change() {
    let mut ui = fixture();
    ui.page.visible = Some(1234);
    ui.page.sources[0].visible = Some(120);
    ui.rebuild_tree();
    let screen = snapshot(ui.page.clone(), None, ui.options.clone(), 200, 30).unwrap();
    assert!(
        screen.contains("12 / 1,234") && screen.contains("12 /   120"),
        "{screen}"
    );
    paint(&mut ui, 200, 30);
    let hover = MouseEvent {
        kind: MouseEventKind::Moved,
        column: ui.view.geo.feeds.right(),
        row: 2,
        modifiers: KeyModifiers::NONE,
    };
    ui.mouse(hover);
    assert_eq!(ui.hover, "side");
    ui.dirty = false;
    ui.mouse(hover);
    assert!(!ui.dirty);
    ui.mouse(MouseEvent { column: 0, ..hover });
    assert!(ui.dirty && ui.hover.is_empty());
}

#[test]
fn snapshot_shift_extends_from_last_click_and_ctrl_keeps_explicit_singleton() {
    let mut ui = fixture();
    ui.page.snapshot = Some(81);
    paint(&mut ui, 140, 30);
    let a = ui.view.geo.articles;
    let click = |ui: &mut Ui, row: u16, modifiers| {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            ui.mouse(MouseEvent {
                kind,
                column: a.x + 1,
                row: a.y + 1 + row,
                modifiers,
            });
        }
    };
    click(&mut ui, 1, KeyModifiers::NONE);
    click(&mut ui, 3, KeyModifiers::CONTROL);
    click(&mut ui, 3, KeyModifiers::CONTROL);
    assert!(ui.is_selected(1) && !ui.is_selected(3) && !ui.detail.reader);
    assert_eq!(ui.index, 3);
    click(&mut ui, 5, KeyModifiers::SHIFT);
    click(&mut ui, 4, KeyModifiers::SHIFT);
    assert_eq!(ui.range, Some((3, 4)));
    click(&mut ui, 7, KeyModifiers::CONTROL);
    click(&mut ui, 9, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(ui.selected_count(), 5);
    assert!(ui.is_selected(3) && ui.is_selected(9) && !ui.is_selected(6));
    assert!(ui.dwell_deadline().is_none());
}
