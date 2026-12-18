//! Perch terminal UI. The owner thread alone mutates navigation state and draws.
//! The backend executes isolated, serial requests on a bounded worker.
mod actions;
mod api;
mod document;
mod dwell;
mod highlights;
mod input;
mod keys;
mod render;
mod state;
mod timing;
mod worker;
pub use api::*;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind,
    },
    execute,
};
use ratatui::{Terminal, backend::TestBackend};
use state::Ui;
use std::{
    io::{self, IsTerminal},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Job {
    continuation: Option<(u64, Vec<String>)>,
    req: Request,
    serial: u64,
    select: usize,
    highlight: bool,
    highlight_filter: Option<String>,
    #[cfg(feature = "inline-images")]
    size: ratatui::layout::Size,
    #[cfg(feature = "inline-images")]
    protocol: String,
}
impl Default for Job {
    fn default() -> Self {
        Self {
            continuation: None,
            req: Request::Poll,
            serial: 0,
            select: 0,
            highlight: true,
            highlight_filter: None,
            #[cfg(feature = "inline-images")]
            size: Default::default(),
            #[cfg(feature = "inline-images")]
            protocol: String::new(),
        }
    }
}
struct Done {
    job: Job,
    result: Result<Response, String>,
    doc: Option<document::Document>,
    match_terms: Option<perch_core::DisplayMatches>,
    #[cfg(feature = "inline-images")]
    image: Option<ratatui_image::protocol::Protocol>,
}
#[cfg(feature = "inline-images")]
fn image_for(job: &Job, bytes: &[u8]) -> Result<ratatui_image::protocol::Protocol, String> {
    use image::{ImageReader, Limits};
    use ratatui_image::{
        Resize,
        picker::{Picker, ProtocolType},
    };
    if bytes.len() > 10 * 1024 * 1024 {
        return Err("Image exceeds 10 MiB".into());
    }
    let mut reader = ImageReader::new(io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Unknown image format")?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|_| "Unsupported or oversized image")?;
    // The input event loop already owns stdin. Never race it for terminal
    // replies; use opt-in Sixel or a portable half-block representation.
    let mut picker = Picker::halfblocks();
    if job.protocol == "sixel" {
        picker.set_protocol_type(ProtocolType::Sixel);
    }
    picker
        .new_protocol(img, job.size, Resize::Fit(None))
        .map_err(|_| "Image conversion failed".to_string())
}
fn work(job: Job, response: Result<Response, String>) -> Done {
    let doc = match &response {
        Ok(Response::Article(a)) => Some(document::Document::parse(a, job.highlight)),
        _ => None,
    };
    #[cfg(feature = "inline-images")]
    let (response, image) = if let Ok(Response::Image(bytes)) = &response {
        match image_for(&job, bytes) {
            Ok(image) => (response, Some(image)),
            Err(e) => (Err(e), None),
        }
    } else {
        (response, None)
    };
    let match_terms = if let (
        Ok(Response::List(_)),
        Request::List {
            query,
            reuse: false,
            ..
        },
    ) = (&response, &job.req)
    {
        let query = perch_core::Query::parse(query).or_else(|err| {
            job.highlight_filter
                .as_deref()
                .map_or(Err(err), perch_core::Query::parse)
        });
        Some(query.map_or_else(|_| Default::default(), |q| q.display_matches()))
    } else {
        None
    };
    Done {
        job,
        result: response,
        doc,
        match_terms,
        #[cfg(feature = "inline-images")]
        image,
    }
}

/// Save a successfully decoded image in its original format to a new file.
/// Call this only from the backend while its privacy permission is held for
/// the exact request epoch. A name must be typed explicitly by the user.
///
/// # Errors
/// Returns an error for invalid format or name, existing destination, or I/O failure.
#[cfg(feature = "inline-images")]
pub fn save_image(image: &ImageSave) -> Result<Response, String> {
    use std::{fs::OpenOptions, io::Write, path::Path};
    let dest = Path::new(&image.path);
    let bytes = &image.bytes;
    let format = image::guess_format(bytes).map_err(|_| "Unknown image format")?;
    let suffix = dest.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if !format
        .extensions_str()
        .iter()
        .any(|ext| ext.eq_ignore_ascii_case(suffix))
    {
        return Err(format!(
            "Use a .{} file for this image",
            format.extensions_str().first().copied().unwrap_or("img")
        ));
    }
    #[cfg(windows)]
    if dest.components().any(|c| match c {
        std::path::Component::Prefix(p) => !matches!(p.kind(), std::path::Prefix::Disk(_)),
        std::path::Component::Normal(part) => part.to_string_lossy().contains(':'),
        _ => false,
    }) {
        return Err("Use a local file path".into());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => "Destination exists; choose another name".to_string(),
            _ => format!("Could not create image: {e}"),
        })?;
    file.write_all(bytes)
        .and_then(|()| file.flush())
        .map_err(|e| format!("Image write failed (file may be incomplete): {e}"))?;
    Ok(Response::Message("Image saved".into()))
}

struct Capture;
impl Drop for Capture {
    fn drop(&mut self) {
        restore_capture();
        let _ = ratatui::try_restore();
    }
}
fn restore_capture() {
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        event::DisableFocusChange,
        DisableMouseCapture,
        crossterm::cursor::Show
    );
}
fn mouse(enabled: bool) -> io::Result<()> {
    if enabled {
        execute!(io::stdout(), EnableMouseCapture)
    } else {
        execute!(io::stdout(), DisableMouseCapture)
    }
}

/// Run the interactive UI until the user closes it. The callback is never run
/// on the drawing thread. Ordered single-row writes drain on exit, and active
/// list builds and bulk operations receive cooperative cancellation.
/// Requires an interactive stdin and stdout and owns the terminal while running.
///
/// # Errors
/// Returns an I/O error if a terminal is unavailable, input/output fails, or
/// the backend worker terminates unexpectedly.
///
/// ~~~no_run
/// use perch_tui::{run, Options, Page, Request, Response};
/// run(|request| Ok(match request {
///     Request::List { .. } => Response::List(Page::default()),
///     _ => Response::Idle,
/// }), Options::default())?;
/// # Ok::<(),std::io::Error>(())
/// ~~~
pub fn run(
    backend: impl FnMut(Request) -> Result<Response, String> + Send + 'static,
    options: Options,
) -> io::Result<()> {
    run_with_shutdown(backend, options, || {})
}

/// Run the TUI and signal the backend to shut down before joining its worker.
/// The callback runs once when quitting begins, or on terminal setup or I/O failure.
/// Accepted ordinary writes can finish after it signals cancellation of other work.
/// Use it to cancel active work or wake blocked operations. It must not panic
/// or wait for a reply from the TUI worker.
///
/// # Errors
/// Returns terminal setup, input/output, or backend worker errors.
///
/// ~~~no_run
/// use perch_tui::{run_with_shutdown, Options, Response};
/// run_with_shutdown(|_| Ok(Response::Idle), Options::default(), || {})?;
/// # Ok::<(),std::io::Error>(())
/// ~~~
pub fn run_with_shutdown(
    backend: impl FnMut(Request) -> Result<Response, String> + Send + 'static,
    options: Options,
    shutdown: impl FnOnce(),
) -> io::Result<()> {
    run_with_hooks(backend, options, shutdown, None)
}

/// Run the reader with optional fixed-label startup milestones. No markers are
/// emitted for later navigation. A hook may correlate its labels with backend
/// timings; it should be nonblocking and must not panic.
///
/// # Errors
/// Returns the terminal or backend worker errors described by [run_with_shutdown].
///
/// ~~~no_run
/// use perch_tui::{run_with_hooks, Options, Response};
/// run_with_hooks(|_| Ok(Response::Idle), Options::default(), || {}, None)?;
/// # Ok::<(),std::io::Error>(())
/// ~~~
pub fn run_with_hooks(
    backend: impl FnMut(Request) -> Result<Response, String> + Send + 'static,
    options: Options,
    shutdown: impl FnOnce(),
    startup_mark: Option<fn(&'static str)>,
) -> io::Result<()> {
    run_with_privacy_hooks(backend, options, shutdown, startup_mark, None)
}

/// Run with an optional nonblocking privacy generation signal. When it changes,
/// suppress stale frames and worker responses until the backend publishes fresh
/// options. Local irreversible exports still require a backend policy gate.
///
/// # Errors
/// Returns the terminal or backend worker errors described by [run_with_shutdown].
pub fn run_with_privacy_hooks(
    backend: impl FnMut(Request) -> Result<Response, String> + Send + 'static,
    options: Options,
    shutdown: impl FnOnce(),
    startup_mark: Option<fn(&'static str)>,
    privacy_epoch: Option<Box<dyn Fn() -> u64>>,
) -> io::Result<()> {
    let shutdown = worker::Shutdown::new(shutdown);
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("The TUI requires an interactive terminal"));
    }
    let mut terminal = ratatui::try_init()?;
    let _guard = Capture;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_capture();
        hook(info);
    }));
    execute!(io::stdout(), EnableBracketedPaste, event::EnableFocusChange)?;
    let mut ui = Ui::new(options);
    let mut capture = ui.view.mouse;
    mouse(capture)?;
    if let Some(mark) = startup_mark {
        mark("terminal_initialized");
    }
    let mut service = worker::Worker::start(backend, shutdown)?;
    ui.initial_list();
    let mut saved_ui = false;
    let mut initial_flush = startup_mark;
    let mut content_mark = startup_mark;
    let mut trace = timing::Trace::open();
    let mut busy_stage = 0;
    let mut running = true;
    let mut previous_wait: Option<dwell::Wait> = None;
    let sync_privacy = |ui: &mut Ui| {
        if let Some(epoch) = &privacy_epoch {
            ui.observe_privacy_epoch(epoch());
        }
    };
    let terminal_result = (|| -> io::Result<()> {
        while running {
            let now = Instant::now();
            let wall = std::time::SystemTime::now();
            ui.dwell.observe_wait(previous_wait.take(), now, wall);
            match service.try_recv() {
                Ok(done) => {
                    sync_privacy(&mut ui);
                    ui.accept(done);
                    busy_stage = 0;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("UI service disconnected"));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            sync_privacy(&mut ui);
            if ui.quit && !saved_ui {
                ui.dwell.cancel();
                ui.stop_prefix(false);
                ui.cancel_list();
                ui.cancel_bulk();
                service.request_shutdown();
                ui.save_ui_state();
                saved_ui = true;
            }
            if !ui.quit {
                ui.tick(now);
                // Do not enqueue a write behind another job. Even after a
                // bounded input burst, an already-ready key beats a deadline.
                ui.schedule_dwell(now, || event::poll(Duration::ZERO))?;
            } else {
                ui.pending.retain(|j| match &j.req {
                    Request::Action { .. } => true,
                    #[cfg(feature = "inline-images")]
                    Request::SaveImage(_) => true,
                    _ => false,
                });
                running = ui.busy.is_some() || !ui.pending.is_empty();
            }
            if ui.busy.is_none()
                && let Some(job) = ui.pending.pop_front()
            {
                ui.busy = Some(now);
                service.send(job)?;
            }
            let stage = ui.busy.map_or(0, |start| progress_stage(start.elapsed()));
            if stage != busy_stage {
                busy_stage = stage;
                ui.dirty = true;
            }
            if capture != ui.view.mouse {
                capture = ui.view.mouse;
                mouse(capture)?;
            }
            let draw_started = trace.as_ref().map(|_| Instant::now());
            sync_privacy(&mut ui);
            if ui.redraw {
                terminal.clear()?;
                ui.redraw = false;
                ui.dirty = true;
            }
            if ui.dirty {
                // A resolved empty list is real content, not the provisional
                // blank frame drawn while waiting for the first reply.
                let first_content = if (ui.page.total.is_some() || !ui.page.rows.is_empty())
                    && !ui.list_invalidated
                {
                    content_mark.take()
                } else {
                    None
                };
                if let Some(mark) = first_content {
                    mark("startup_first_draw_begin");
                }
                if let Some(trace) = &mut trace {
                    let draw = draw_started.expect("timed frame has a start");
                    let mut rendered = draw;
                    terminal.draw(|f| {
                        render::render(&mut ui, f);
                        rendered = Instant::now();
                    })?;
                    trace.painted(
                        draw,
                        rendered,
                        Instant::now(),
                        ui.query_serial,
                        ui.fetching_list,
                    );
                } else {
                    terminal.draw(|f| render::render(&mut ui, f))?;
                }
                if let Some(mark) = initial_flush.take() {
                    mark("startup_initial_flush");
                }
                if let Some(mark) = first_content {
                    mark("startup_first_flush");
                }
                ui.dirty = false;
            }
            let delay = next_wait(&ui, Instant::now());
            if ui.dwell.active() {
                previous_wait = Some(dwell::Wait::new(now, wall, delay));
            }
            if !running {
                break;
            }
            if ui.quit {
                thread::sleep(Duration::from_millis(8));
                continue;
            }
            let mut poll_start = Instant::now();
            let ready =
                if ui.fetching_list && !ui.replacing_list && service.waiting_for_reused_page() {
                    // Prefer input that is already ready. Only a dispatched page
                    // turn waits on the reply channel, which wakes as soon as the
                    // rows arrive instead of waiting out a Windows input-poll tick.
                    if event::poll(Duration::ZERO)? {
                        true
                    } else if let Some(done) =
                        service.wait_for_reused_page(delay.min(Duration::from_millis(8)))?
                    {
                        sync_privacy(&mut ui);
                        ui.accept(done);
                        busy_stage = 0;
                        continue;
                    } else {
                        poll_start = Instant::now();
                        event::poll(Duration::ZERO)?
                    }
                } else {
                    event::poll(delay)?
                };
            if ready {
                sync_privacy(&mut ui);
                let batch = Instant::now();
                // The first article input can arm dwell when no previous wait
                // was being measured. Guard that batch too: terminal processing
                // can stall after selection and before the next loop top.
                let first_dwell_wait = (previous_wait.is_none()
                    && ui.options.auto_mark_read_delay.is_some())
                .then(|| dwell::Wait::new(batch, std::time::SystemTime::now(), Duration::ZERO));
                // A ready burst gets one frame; a single input never waits for a
                // fixed frame gate. The bounded drain cannot starve the worker.
                for _ in 0..8 {
                    let ready = Instant::now();
                    let event = event::read()?;
                    if let Some(trace) = &mut trace {
                        let read = Instant::now();
                        let mut decided = read;
                        let previous = ui.query_serial;
                        let kind = apply_event(&mut ui, event, Some(&mut decided));
                        if ui.dirty || ui.redraw {
                            trace.input(timing::Input {
                                kind,
                                poll_start,
                                ready,
                                read,
                                decided,
                                applied: Instant::now(),
                                list_generation: (ui.fetching_list && ui.query_serial != previous)
                                    .then_some(ui.query_serial),
                            });
                        }
                    } else {
                        apply_event(&mut ui, event, None);
                    }
                    if ui.quit || batch.elapsed() >= Duration::from_millis(1) {
                        break;
                    }
                    poll_start = Instant::now();
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
                if previous_wait.is_none() && ui.dwell.active() {
                    previous_wait = first_dwell_wait;
                }
            }
        }
        Ok(())
    })();
    ui.stop_prefix(false);
    ui.dwell.cancel();
    ui.cancel_list();
    ui.cancel_bulk();
    let cleanup = service.close();
    terminal_result?;
    cleanup?;
    if let Some(trace) = trace {
        trace.write()?;
    }
    Ok(())
}

fn progress_stage(elapsed: Duration) -> u8 {
    match elapsed.as_millis() {
        0..=99 => 0,
        100..=499 => 1,
        500..=1999 => 2,
        _ => 3,
    }
}

fn next_wait(ui: &Ui, now: Instant) -> Duration {
    let mut wait = (ui.last_poll + ui.poll_interval()).saturating_duration_since(now);
    for due in [
        ui.dwell_deadline(),
        ui.preview_at,
        ui.search_at,
        ui.scope_at,
        ui.note.as_ref().map(|n| n.1),
    ]
    .into_iter()
    .flatten()
    {
        wait = wait.min(due.saturating_duration_since(now));
    }
    if !ui.prefix.is_empty() {
        let elapsed = now.saturating_duration_since(ui.prefix_at);
        if !ui.show_prefix {
            wait = wait.min(ui.prefix_delay.saturating_sub(elapsed));
        }
        if !ui.prefix_timeout.is_zero() {
            wait = wait.min(ui.prefix_timeout.saturating_sub(elapsed));
        }
    }
    if let Some(since) = ui.busy {
        wait = wait.min(Duration::from_millis(
            if since.elapsed() < Duration::from_millis(16) {
                2
            } else {
                8
            },
        ));
    }
    // An expired deadline is handled during the next iteration even if it
    // became due after tick. Never spin during a nearly idle wait.
    wait.max(Duration::from_millis(1))
}

fn apply_event(ui: &mut Ui, event: Event, decision: Option<&mut Instant>) -> &'static str {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            ui.key_with_timing(key, decision);
            "key"
        }
        Event::Mouse(m) => {
            let kind = match m.kind {
                event::MouseEventKind::ScrollUp | event::MouseEventKind::ScrollDown => "scroll",
                _ => "mouse",
            };
            ui.mouse(m);
            kind
        }
        Event::Resize(..) => {
            ui.feed_width = 0;
            ui.rebuild_tree();
            ui.detail.selection = None;
            ui.dirty = true;
            ui.redraw = true;
            "resize"
        }
        Event::Paste(txt) => {
            if let Some(p) = &mut ui.prompt {
                p.editor.insert(&txt);
                ui.edited();
            }
            "paste"
        }
        Event::FocusGained => {
            ui.dwell.focus(true);
            ui.redraw = true;
            ui.action_on("focus", vec![], "true");
            "focus"
        }
        Event::FocusLost => {
            if !ui.prefix.is_empty() {
                ui.prefix.clear();
                ui.show_prefix = false;
                ui.dirty = true;
            }
            ui.dwell.focus(false);
            ui.action_on("focus", vec![], "false");
            "focus"
        }
        _ => "ignored",
    }
}

/// Render a deterministic text capture with Ratatui's actual frame renderer.
/// The caller supplies public or test data. No terminal or network is opened.
///
/// # Errors
/// Returns an I/O error if drawing to the test backend fails.
///
/// ~~~
/// use perch_tui::{Options, Page, snapshot};
/// let text = snapshot(Page::default(), None, Options::default(), 80, 24)?;
/// assert!(text.contains("No subscriptions yet"));
/// # Ok::<(),std::io::Error>(())
/// ~~~
pub fn snapshot(
    page: Page,
    article: Option<Article>,
    options: Options,
    width: u16,
    height: u16,
) -> io::Result<String> {
    let mut ui = Ui::new(options);
    ui.page = page;
    ui.rebuild_tree();
    if let Some(a) = article
        && ui.current().is_some_and(|r| r.id == a.row.id)
    {
        ui.detail.doc = document::Document::parse(&a, true);
        ui.detail.value = Some(a);
    }
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).unwrap_or_else(|never| match never {});
    terminal
        .draw(|f| render::render(&mut ui, f))
        .unwrap_or_else(|never| match never {});
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..height {
        let mut line = String::new();
        let mut x = 0;
        while x < width {
            let s = buf[(x, y)].symbol();
            line.push_str(s);
            x = x.saturating_add(unicode_width::UnicodeWidthStr::width(s).max(1) as u16);
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
