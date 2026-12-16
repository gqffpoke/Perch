use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use perch_storage::{Change, ListSnapshot, Store};
use perch_tui::{BulkPhase, Response, Selection};

use super::{Backend, Engine, Work, guard, now, panel};

pub(super) struct BulkRequest {
    pub snapshot: u64,
    pub selection: Selection,
    pub operation: String,
    pub value: String,
    pub phase: BulkPhase,
    pub cancel: Arc<AtomicBool>,
}

enum Operation {
    State(Change),
    Remove { forget: bool },
    Copy(String),
    Tags,
}

pub(super) struct Prepared {
    token: u64,
    version: u64,
    snapshot: u64,
    name: String,
    value: String,
    ids: Vec<i64>,
    operation: Operation,
    may_undo: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TagEdit {
    name: String,
    add: bool,
}

pub(super) fn tag_patch(value: &str) -> Result<Change> {
    if value.len() > 64 * 1024 {
        bail!("Tag patch is too large.");
    }
    let entries: Vec<TagEdit> = serde_json::from_str(value).context("Invalid tag patch.")?;
    if entries.is_empty() || entries.len() > 256 {
        bail!("Use one to 256 tag edits.");
    }
    let mut changed = BTreeMap::new();
    for tag in entries {
        let trimmed = tag.name.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            bail!("Invalid tag name.");
        }
        changed.insert(
            perch_core::normalize(trimmed),
            (trimmed.to_owned(), tag.add),
        );
    }
    Ok(Change::PatchTags(changed.into_values().collect()))
}

fn operation(name: &str, value: &str) -> Result<Operation> {
    use Change::*;
    let op = match name {
        "read" | "feed_read" | "all_read" => Read(true),
        "unread" => Read(false),
        "star" => Star(true),
        "unstar" => Star(false),
        "later" => Later(true),
        "unlater" => Later(false),
        "hide" => Hide(true),
        "unhide" => Hide(false),
        "hide_read" => HideRead,
        "tag_add" | "tag_remove" => {
            if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
                bail!("Invalid tag name.");
            }
            if name == "tag_add" {
                AddTag(value.trim().into())
            } else {
                RemoveTag(value.trim().into())
            }
        }
        "tag_patch" => tag_patch(value)?,
        "delete" | "forget" => {
            return Ok(Operation::Remove {
                forget: name == "forget",
            });
        }
        "copy_articles" => return Ok(Operation::Copy(value.to_owned())),
        "tag_stats" => return Ok(Operation::Tags),
        _ => bail!("Unsupported bulk operation."),
    };
    Ok(Operation::State(op))
}

fn active(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(perch_storage::Error::Cancelled.into());
    }
    Ok(())
}

fn selected(view: &ListSnapshot, selector: &Selection, cancel: &AtomicBool) -> Result<Vec<i64>> {
    active(cancel)?;
    let exclusions: HashSet<_> = selector.exclude.iter().copied().collect();
    let mut included: BTreeSet<_> = selector
        .include
        .iter()
        .copied()
        .filter(|i| *i < view.total())
        .collect();
    let range = selector
        .range
        .map(|(a, b)| a.min(b)..b.max(a).saturating_add(1).min(view.total()));
    let capacity = range
        .as_ref()
        .map_or(0, |r| r.len())
        .saturating_add(included.len())
        .min(view.total());
    let mut out = Vec::with_capacity(capacity);
    let older = if let Some((reference, _)) = selector.older {
        let cutoff = view
            .cutoff(reference)?
            .context("The cutoff article is not in this browse view. Select it again.")?;
        Some((reference, cutoff))
    } else {
        None
    };
    let mut capture = |rank, id| {
        if !exclusions.contains(&rank) {
            out.push(id);
        }
        Ok(())
    };
    if let Some(range) = range {
        included.retain(|p| !range.contains(p));
        // Iterate sparse ordinals before/after the range without scanning unrelated slots.
        let after = included.split_off(&range.start);
        for i in included {
            view.visit_filtered_ids(i..i + 1, older, cancel, &mut capture)?;
        }
        view.visit_filtered_ids(range, older, cancel, &mut capture)?;
        included = after;
    }
    for i in included {
        view.visit_filtered_ids(i..i + 1, older, cancel, &mut capture)?;
    }
    active(cancel)?;
    Ok(out)
}

impl Backend {
    pub(super) fn bulk(&mut self, request: BulkRequest) -> Result<Response> {
        active(&request.cancel)?;
        match request.phase {
            BulkPhase::Preview => self.prepare_bulk(request),
            BulkPhase::Commit {
                token,
                allow_no_undo,
            } => self.commit_bulk(request, token, allow_no_undo),
        }
    }
    fn prepare_bulk(&mut self, request: BulkRequest) -> Result<Response> {
        let started = Instant::now();
        self.prepared = None;
        let op = operation(&request.operation, &request.value)?;
        let readonly = matches!(op, Operation::Copy(_) | Operation::Tags);
        if !readonly {
            guard(&self.engine)?;
        }
        let version = self.engine.version();
        let ids = if request.snapshot == 0 {
            let feed = match request.operation.as_str() {
                "all_read" => None,
                "feed_read" => Some(
                    request
                        .value
                        .parse::<i64>()
                        .ok()
                        .filter(|&id| id > 0)
                        .context("No subscription selected.")?,
                ),
                _ => bail!("A current browse snapshot is required."),
            };
            self.engine
                .read(|db| Ok(db.unread_targets(feed, request.cancel.clone())?))?
        } else {
            let current = self
                .rows
                .as_ref()
                .filter(|s| s.token == request.snapshot)
                .context("The browse view changed. Select the articles again.")?;
            selected(&current.view, &request.selection, &request.cancel)?
        };
        let collected = started.elapsed();
        let original = ids.len();
        let (ids, estimate) = if let Operation::State(change) = &op {
            self.engine.plan(|db| {
                Ok(db.plan_live_simple_change(ids, change, now(), request.cancel.clone())?)
            })?
        } else {
            (ids, None)
        };
        let ids = if estimate.is_some() {
            ids
        } else {
            self.engine
                .read(|db| Ok(db.filter_existing_ids(&ids, &request.cancel)?))?
        };
        let validated = started.elapsed();
        let skipped = original.saturating_sub(ids.len());
        if ids.len() > 1024 && !readonly {
            self.engine.allow_work(Work::Large)?;
        }
        if matches!(op, Operation::Tags) {
            let stats = self
                .engine
                .read(|db| tag_stats(db, &ids, request.cancel.clone()))?;
            return panel("Edit tags", stats);
        }
        let (selected, count, may_undo) = match &op {
            Operation::State(change) => {
                let plan = match estimate {
                    Some(plan) => plan,
                    None => self.engine.plan(|db| {
                        Ok(db.plan_change_with_cancel(
                            &ids,
                            change,
                            now(),
                            request.cancel.clone(),
                        )?)
                    })?,
                };
                (plan.selected, plan.changed, plan.fits_undo())
            }
            Operation::Remove { .. } | Operation::Copy(_) => (ids.len(), ids.len(), readonly),
            Operation::Tags => unreachable!(),
        };
        active(&request.cancel)?;
        if version != self.engine.version() {
            bail!("The profile changed during the preview. Preview the action again.");
        }
        tracing::debug!(
            selected,
            changed = count,
            skipped,
            frozen_date = request.selection.older.is_some(),
            select_ms = collected.as_secs_f64() * 1000.0,
            validate_ms = validated.saturating_sub(collected).as_secs_f64() * 1000.0,
            remaining_ms = started.elapsed().saturating_sub(validated).as_secs_f64() * 1000.0,
            "Bulk preview stages"
        );
        let token = self.token();
        let mut summary = if readonly {
            format!("{selected} selected; {count} articles to copy.")
        } else if may_undo {
            format!("{selected} selected; {count} articles would change. Undo is available.")
        } else {
            format!(
                "{selected} selected; {count} articles would change. This cannot be undone. History that overlaps these articles and the redo branch may be removed."
            )
        };
        if skipped > 0 {
            summary.push_str(&format!(" {skipped} no longer available and excluded."));
        }
        self.prepared = Some(Prepared {
            token,
            version,
            snapshot: request.snapshot,
            name: request.operation,
            value: request.value,
            ids,
            operation: op,
            may_undo,
        });
        Ok(Response::BulkPreview {
            token,
            count,
            undoable: may_undo,
            summary,
        })
    }

    fn commit_bulk(
        &mut self,
        request: BulkRequest,
        token: u64,
        allow_no_undo: bool,
    ) -> Result<Response> {
        let plan = self
            .prepared
            .take()
            .filter(|p| {
                p.token == token
                    && p.name == request.operation
                    && p.value == request.value
                    && p.snapshot == request.snapshot
            })
            .context("That confirmation has expired. Preview the action again.")?;
        if plan.snapshot != 0 && self.rows.as_ref().is_none_or(|s| s.token != plan.snapshot) {
            bail!("The browse view changed. Select the articles again.");
        }
        if !plan.may_undo && !allow_no_undo {
            bail!(
                "No changes made. This operation needs explicit consent to continue without Undo."
            );
        }
        active(&request.cancel)?;
        if let Operation::Copy(format) = plan.operation {
            if self.engine.version() != plan.version {
                bail!("The profile changed. Preview the action again.");
            }
            let count = copy(&self.engine, &plan.ids, &format, &request.cancel)?;
            return Ok(Response::Message(format!("Copied {count} articles.")));
        }
        guard(&self.engine)?;
        if plan.ids.len() > 1024 {
            self.engine.allow_work(Work::Large)?;
        }
        let started = Instant::now();
        let count = self.engine.write(|db| {
            if self.engine.version() != plan.version {
                bail!("The profile changed. Preview the action again.");
            }
            active(&request.cancel)?;
            match plan.operation {
                Operation::State(change) if plan.may_undo => {
                    Ok(db.change_with_cancel(&plan.ids, &change, now(), request.cancel)?)
                }
                Operation::State(change) => Ok(db.change_untracked_with_cancel(
                    &plan.ids,
                    &change,
                    now(),
                    request.cancel,
                )?),
                Operation::Remove { forget } => {
                    Ok(db.delete_with_cancel(&plan.ids, forget, request.cancel)?)
                }
                _ => unreachable!(),
            }
        })?;
        tracing::debug!(
            changed = count,
            commit_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Bulk commit"
        );
        Ok(Response::Message(format!("Changed {count} articles.")))
    }
}

fn tag_stats(db: &Store, ids: &[i64], cancel: Arc<AtomicBool>) -> Result<Vec<String>> {
    let (visible, counts) = db.selection_tag_counts(ids, cancel)?;
    Ok(counts
        .into_iter()
        .map(|(name, count)| {
            let label = match count {
                0 => "[ ]",
                n if n == visible => "[✓]",
                _ => "[-]",
            };
            format!("{label} {name}")
        })
        .collect())
}

fn copy(engine: &Engine, ids: &[i64], format: &str, cancel: &AtomicBool) -> Result<usize> {
    let (text, count) = engine.read(|db| {
        let mut text = String::new();
        let mut n = 0;
        for group in ids.chunks(512) {
            active(cancel)?;
            for article in db.articles_by_id(group)? {
                let a = db.article(article.id)?;
                let line = match format {
                    "markdown" => format!(
                        "[{}]({})",
                        a.entry.title.replace('[', "\\[").replace(']', "\\]"),
                        a.entry.url
                    ),
                    "feed" => db
                        .feed(a.entry.feed_id)
                        .ok()
                        .filter(|f| f.auth.is_none())
                        .map(|f| f.url)
                        .unwrap_or_default(),
                    _ => a.entry.url,
                };
                if !line.is_empty() {
                    text.push_str(&line);
                    text.push('\n');
                    n += 1;
                }
                if text.len() > 16 * 1024 * 1024 {
                    bail!("Clipboard output exceeds 16 MiB. Select fewer articles.");
                }
            }
        }
        active(cancel)?;
        Ok((text, n))
    })?;
    if count != 0 {
        perch_platform::copy(text.trim_end_matches('\n'))?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_storage::{Entry, Feed};

    #[test]
    fn tag_picker_counts_all_some_none_across_the_frozen_selection() {
        let temp = tempfile::tempdir().unwrap();
        let db = Store::open(temp.path().join("perch.db")).unwrap();
        let feed = db
            .add_feed(&Feed {
                url: "https://example.invalid/feed".into(),
                ..Feed::default()
            })
            .unwrap();
        let ids = db
            .ingest(
                feed,
                &(0..3)
                    .map(|i| Entry {
                        url: format!("https://example.invalid/article/{i}"),
                        title: format!("Item {i}"),
                        ..Entry::default()
                    })
                    .collect::<Vec<_>>(),
                100,
            )
            .unwrap()
            .new;
        db.change(&ids[..2], &Change::AddTag("all".into()), 101)
            .unwrap();
        db.change(&[ids[0]], &Change::AddTag("some".into()), 101)
            .unwrap();
        db.change(&[ids[2]], &Change::AddTag("elsewhere".into()), 101)
            .unwrap();
        db.change(&[ids[1]], &Change::RemoveTag("inactive".into()), 101)
            .unwrap();
        let reader = Store::reader(temp.path().join("perch.db")).unwrap();
        let panel = tag_stats(&reader, &ids[..2], Arc::default()).unwrap();
        assert_eq!(
            panel,
            ["[✓] all", "[ ] elsewhere", "[ ] inactive", "[-] some"]
        );
        let stop = Arc::new(AtomicBool::new(true));
        assert!(
            tag_stats(&reader, &ids[..2], stop)
                .unwrap_err()
                .downcast_ref::<perch_storage::Error>()
                .is_some()
        );
    }
}
