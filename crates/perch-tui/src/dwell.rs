//! One deliberate selection, one deadline, at most one cancellable write.
//! No per-navigation allocations or sleeping tasks. Only the UI owner changes
//! this state. The worker receives a unique token at the point of dispatch.
use crate::{
    Job, Options, Request, Response,
    state::{Action, Focus, Ui},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

/// `Instant` can include or exclude suspension, depending on the platform.
/// Wall time never advances a deadline. It can only veto a suspect interval.
pub(super) struct Wait {
    start: Instant,
    wall: SystemTime,
    planned: Duration,
}

impl Wait {
    pub fn new(start: Instant, wall: SystemTime, planned: Duration) -> Self {
        Self {
            start,
            wall,
            planned,
        }
    }

    pub fn interrupted(self, now: Instant, wall: SystemTime) -> bool {
        const SLACK: Duration = Duration::from_millis(500);
        let Some(elapsed) = now.checked_duration_since(self.start) else {
            return true;
        };
        let Ok(real) = wall.duration_since(self.wall) else {
            return true;
        };
        elapsed > self.planned + SLACK || real.abs_diff(elapsed) > SLACK
    }
}

struct Intent {
    id: i64,
    read_epoch: i64,
    due: Option<Instant>,
    saving: Option<Arc<AtomicBool>>,
}

impl Intent {
    fn reset(&mut self, options: &Options, now: Instant) {
        if let Some(cancel) = self.saving.take() {
            cancel.store(true, Ordering::Release);
        }
        self.due = options
            .auto_mark_read_delay
            .filter(|delay| !delay.is_zero())
            .and_then(|delay| now.checked_add(delay));
    }
}

impl Drop for Intent {
    fn drop(&mut self) {
        if let Some(cancel) = &self.saving {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Page turns can cross several asynchronous requests. The intent is bound to
/// the navigation, not to the old visible row while the destination is unknown.
struct PageMove {
    from: Option<i64>,
}

#[derive(Default)]
pub(super) struct Dwell {
    unfocused: bool,
    selection: Option<Intent>,
    suppressed: Option<i64>,
    moving: Option<PageMove>,
}

impl Dwell {
    pub fn active(&self) -> bool {
        self.selection.is_some() || self.moving.is_some()
    }

    /// Do not count suspension or a blocked terminal as intentional dwell.
    pub fn observe_wait(&mut self, wait: Option<Wait>, now: Instant, wall: SystemTime) {
        if wait.is_some_and(|wait| wait.interrupted(now, wall)) {
            self.cancel();
        }
    }

    pub fn cancel(&mut self) {
        self.selection = None;
        self.moving = None;
    }

    pub fn clear_private_state(&mut self) {
        self.cancel();
        self.suppressed = None;
    }

    pub fn focus(&mut self, focused: bool) {
        self.unfocused = !focused;
        if !focused {
            self.cancel();
        }
    }

    pub fn reload(&mut self, old: &Options, new: &Options, now: Instant) {
        if (old.auto_mark_read_delay != new.auto_mark_read_delay
            || old.auto_mark_read_epoch != new.auto_mark_read_epoch)
            && let Some(intent) = &mut self.selection
        {
            // A shorter delay never spends time accumulated under the old one.
            intent.reset(new, now);
        }
    }
}

impl Ui {
    fn dwell_context(&self) -> bool {
        #[cfg(feature = "inline-images")]
        if self.image.is_some() {
            return false;
        }
        !self.dwell.unfocused
            && !self.quit
            && self.prefix.is_empty()
            && !self.options.read_only
            && !self.options.privacy_held
            && self.options.recovery.is_none()
            && self.view.focus == Focus::Articles
            && !self.list_invalidated
            && self.scope_at.is_none()
            && self.pending_feed_switch.is_none()
            && !self.detail.reader
            && self.detail.spotlight.is_none()
            && self.anchor.is_none()
            && self.selected_count() == 0
            && self.prompt.is_none()
            && self.panel.is_none()
            && self.confirm.is_none()
            && self.bulk_confirm.is_none()
            && self.bulk_cancel.is_none()
    }

    fn pending_dwell_move(&self) -> bool {
        self.fetching_list
            || self
                .prefix_list
                .as_ref()
                .is_some_and(|prefix| prefix.deferred.is_some())
    }

    /// Only navigation input (not restore, rebuild or refresh) calls this.
    pub fn dwell_move(&mut self, from: Option<i64>) {
        if !self.dwell_context() {
            self.dwell.cancel();
        } else if self.pending_dwell_move() {
            self.dwell.cancel();
            self.dwell.moving = Some(PageMove { from });
        } else if self.current().map(|r| r.id) != from {
            self.select_for_dwell(Instant::now());
        }
    }

    pub fn finish_dwell_move(&mut self) {
        if self.dwell.moving.is_some()
            && !self.pending_dwell_move()
            && let Some(movement) = self.dwell.moving.take()
        {
            self.dwell_move(movement.from);
        }
    }

    pub fn select_for_dwell(&mut self, now: Instant) {
        self.reconcile_dwell();
        if !self.dwell_context() || self.pending_dwell_move() {
            return;
        }
        let Some(row) = self.current().filter(|row| !row.read && !row.hidden) else {
            return;
        };
        if self.dwell.suppressed == Some(row.id) || self.dwell.selection.is_some() {
            return;
        }
        let mut intent = Intent {
            id: row.id,
            read_epoch: row.read_epoch,
            due: None,
            saving: None,
        };
        intent.reset(&self.options, now);
        self.dwell.selection = Some(intent);
    }

    /// Each state transition can revoke permission, never grant it. A programmatic
    /// selection change must not cascade through All Unread.
    pub fn reconcile_dwell(&mut self) {
        let current_id = self.current().map(|row| row.id);
        if self.dwell.suppressed != current_id {
            self.dwell.suppressed = None;
        }
        if !self.dwell.active() {
            return;
        }
        if !self.dwell_context() {
            self.dwell.cancel();
            return;
        }
        // Only the worker completion path can resolve a pending page turn.
        // Esc / Ctrl+C or superseding input must not leave an orphaned move
        // that a later, unrelated response could accidentally authorize.
        if self.dwell.moving.is_some() && !self.pending_dwell_move() {
            self.dwell.moving = None;
        }
        if let Some(intent) = &self.dwell.selection {
            if self.pending_dwell_move() || current_id != Some(intent.id) {
                self.dwell.cancel();
            } else if self
                .current()
                .is_none_or(|row| row.read || row.hidden || row.read_epoch != intent.read_epoch)
            {
                self.dwell.suppressed = current_id;
                self.dwell.cancel();
            }
        }
    }

    /// Manual decisions win even before their worker responses arrive. The
    /// same row cannot be rearmed by a click after a manual unread or Undo.
    pub fn dwell_action(&mut self, action: &Action) {
        let current_id = self.current().map(|row| row.id);
        if matches!(
            action.name.as_str(),
            "undo" | "redo" | "all_read" | "feed_read"
        ) || matches!(
            action.name.as_str(),
            "view" | "open" | "read" | "unread" | "hide" | "hide_read" | "delete" | "forget"
        ) && current_id.is_some_and(|id| action.ids.contains(&id))
        {
            self.dwell.cancel();
            self.dwell.suppressed = current_id;
        }
    }

    /// Never shorten the input wait for a write that cannot yet be dispatched.
    pub fn dwell_deadline(&self) -> Option<Instant> {
        if self.busy.is_some() || !self.pending.is_empty() {
            return None;
        }
        self.dwell.selection.as_ref()?.due
    }

    /// Poll input only at the actual deadline and while the worker is free.
    pub fn schedule_dwell(
        &mut self,
        now: Instant,
        input_ready: impl FnOnce() -> std::io::Result<bool>,
    ) -> std::io::Result<()> {
        if self.dwell_deadline().is_some_and(|due| due <= now)
            && !input_ready()?
            && let Some(job) = self.dwell_request(now)
        {
            self.queue(job);
        }
        Ok(())
    }

    fn dwell_request(&mut self, now: Instant) -> Option<Job> {
        self.reconcile_dwell();
        if self.dwell_deadline()? > now {
            return None;
        }
        let delay_ms = self
            .options
            .auto_mark_read_delay?
            .as_millis()
            .try_into()
            .ok()?;
        let intent = self.dwell.selection.as_mut()?;
        let cancel = Arc::new(AtomicBool::new(false));
        intent.due = None;
        intent.saving = Some(cancel.clone());
        Some(Job {
            req: Request::AutoMarkRead {
                id: intent.id,
                read_epoch: intent.read_epoch,
                policy_epoch: self.options.auto_mark_read_epoch,
                delay_ms,
                cancel,
            },
            serial: self.query_serial,
            ..Default::default()
        })
    }

    pub fn finish_dwell_request(
        &mut self,
        id: i64,
        cancel: &Arc<AtomicBool>,
        result: &Result<Response, String>,
    ) {
        if let Some(intent) = &mut self.dwell.selection
            && intent
                .saving
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, cancel))
        {
            intent.saving = None;
            if matches!(result, Ok(Response::Idle | Response::Options(_))) {
                // A just-updated policy may reach us in the next Poll; let
                // only a changed policy create a fresh timer in this case.
                return;
            }
            self.dwell.cancel();
            self.dwell.suppressed = Some(id);
        }
    }
}
