//! Single-use rule previews: commit the exact displayed effects or ask for a
//! new preview if a different action, data generation, or settings intervened.
use anyhow::{Result, bail};
use perch_core::{Clock, Effects, Rule, RuleSet, Trigger, normalize};
use perch_storage::Article;

use crate::engine::{ConfigIssue, Engine, now};

const MAX_ARTICLES: usize = 512;
const MAX_PLAN_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct PreparedRules {
    generation: u64,
    rules: Vec<Rule>,
    timezone: String,
    ids: Vec<i64>,
    name: String,
    effects: Vec<(i64, Effects)>,
}

impl PreparedRules {
    pub(super) fn build(engine: &Engine, ids: &[i64], name: &str) -> Result<(Self, Vec<String>)> {
        let ids = selection(ids)?;
        let generation = engine.version();
        let settings = engine.settings();
        let timezone = settings.config.ui.datetime.timezone;
        let rules = settings.rules;
        let name = name.trim().to_owned();
        if !name.is_empty() && !rules.iter().any(|rule| rule.id == name) {
            bail!("Unknown rule identifier.");
        }

        let stamp = now();
        let clock = Clock::new(stamp, &timezone).map_err(ConfigIssue::from_error)?;
        let set = RuleSet::compile(&rules).map_err(ConfigIssue::from_error)?;
        let (effects, mut lines) = engine.read(|db| {
            // A single read transaction guarantees that all article data,
            // manual overrides and stored reasons belong to the same snapshot.
            db.read_snapshot::<_, anyhow::Error>(|db| {
                let mut effects = Vec::new();
                let mut lines = Vec::new();
                let mut bytes = 0usize;
                for &id in &ids {
                    if engine.stopping() {
                        return Err(perch_storage::Error::Cancelled.into());
                    }
                    let docs = db.documents(id, true)?;
                    let manual = db.manual(id)?;
                    let effect = set
                        .evaluate_at(&docs, &manual, Trigger::Manual, &clock)
                        .map_err(ConfigIssue::from_error)?;
                    let old = db.rule_reasons(id)?;
                    if !name.is_empty()
                        && !effect.matched.iter().any(|r| r == &name)
                        && !old.iter().any(|r| r.rule_id == name)
                    {
                        continue;
                    }
                    let before = db.article(id)?;
                    let mut pieces = differences(&before, &effect);
                    if old != effect.reasons {
                        let before_ids = old
                            .iter()
                            .map(|r| r.rule_id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let after_ids = effect.matched.join(", ");
                        let labels = if before_ids == after_ids {
                            "rule provenance changed".into()
                        } else {
                            format!("rules [{before_ids}] → [{after_ids}]")
                        };
                        pieces.push(labels);
                    }
                    if pieces.is_empty() {
                        continue;
                    }
                    bytes = bytes.saturating_add(serde_json::to_vec(&effect)?.len());
                    if bytes > MAX_PLAN_BYTES {
                        bail!("The rule preview is too large. Select fewer articles.");
                    }
                    lines.push(format!("#{id}  {}", pieces.join(" · ")));
                    effects.push((id, effect));
                }
                Ok((effects, lines))
            })
        })?;
        let plan = Self {
            generation,
            rules,
            timezone,
            ids,
            name,
            effects,
        };
        plan.still_current(engine)?;
        lines.insert(
            0,
            format!(
                "{} selected; {} would change (no notifications).",
                plan.ids.len(),
                plan.effects.len()
            ),
        );
        Ok((plan, lines))
    }

    fn still_current(&self, engine: &Engine) -> Result<()> {
        let active = engine.settings();
        if engine.version() != self.generation
            || active.rules != self.rules
            || active.config.ui.datetime.timezone != self.timezone
        {
            bail!("The profile or rules changed after preview. Review a new preview.");
        }
        Ok(())
    }

    pub(super) fn commit(self, engine: &Engine, ids: &[i64], name: &str) -> Result<usize> {
        if self.ids != selection(ids)? || self.name != name.trim() {
            bail!("The selection changed after preview. Review a new preview.");
        }
        super::guard(engine)?;
        self.still_current(engine)?;
        if self.effects.is_empty() {
            return Ok(0);
        }
        engine.write(|db| {
            self.still_current(engine)?;
            Ok(db.apply_effects_observed(
                self.effects.into_iter().map(Ok),
                now(),
                true,
                engine.shutdown_flag(),
            )?)
        })
    }
}

fn selection(ids: &[i64]) -> Result<Vec<i64>> {
    if ids.is_empty() {
        bail!(
            "Select articles to preview, or use 'perch job start rule-apply --yes' for the entire profile."
        );
    }
    if ids.len() > MAX_ARTICLES {
        bail!("The rule preview supports up to {MAX_ARTICLES} articles at once.");
    }
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn differences(before: &Article, after: &Effects) -> Vec<String> {
    let mut pieces = Vec::new();
    for (name, from, to) in [
        ("read", before.read_at.is_some(), after.read),
        ("star", before.starred, after.starred),
        ("read later", before.read_later, after.read_later),
        ("hidden", before.hidden, after.hidden),
    ] {
        if from != to {
            pieces.push(format!("{name} {from} → {to}"));
        }
    }
    if before.score != after.score {
        pieces.push(format!("score {} → {}", before.score, after.score));
    }
    let current = before
        .tags
        .iter()
        .map(|tag| normalize(tag))
        .collect::<std::collections::BTreeSet<_>>();
    let next = after
        .tags
        .iter()
        .map(|tag| normalize(tag))
        .collect::<std::collections::BTreeSet<_>>();
    if current != next {
        let add = next
            .difference(&current)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let remove = current
            .difference(&next)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        pieces.push(format!("tags +[{add}] −[{remove}]"));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_and_opml_confirmation_cannot_apply_a_different_preview() -> Result<()> {
        use crate::ui::Backend;
        use perch_app::config::Paths;
        use perch_storage::{Change, Entry, Feed};
        use std::{fs, sync::Arc};

        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let config = root.path().join("config");
        fs::create_dir(&data)?;
        fs::create_dir(&config)?;
        fs::write(config.join("config.toml"), "[general]\noffline=true\n")?;
        fs::write(
            config.join("rules.toml"),
            "schema_version=1\n[[rules]]\nid='fixture'\nname='fixture'\ncondition='title:Original'\n[[rules.actions]]\ntype='hide'\n",
        )?;
        let engine = Arc::new(Engine::new(
            Paths {
                profile: "default".into(),
                config,
                db: data.join("perch.db"),
                cache: data.join("cache"),
                state: data.join("state"),
                logs: data.join("logs"),
                backups: data.join("backups"),
                data,
            },
            false,
        )?);
        let id = engine.write(|db| {
            let feed = db.add_feed(&Feed {
                url: "https://plan.invalid/feed".into(),
                ..Feed::default()
            })?;
            let article = Entry {
                title: "Original title".into(),
                url: "https://plan.invalid/story".into(),
                ..Entry::default()
            };
            Ok(db.ingest(feed, &[article], now())?.new[0])
        })?;
        let (preview, lines) = PreparedRules::build(&engine, &[id], "fixture")?;
        assert!(
            lines
                .iter()
                .any(|line| line.contains("hidden false → true"))
        );
        engine.change(&[id], Change::Star(true))?;
        assert!(preview.commit(&engine, &[id], "fixture").is_err());
        assert!(!engine.read(|db| Ok(db.article(id)?.hidden))?);
        let (preview, _) = PreparedRules::build(&engine, &[id], "fixture")?;
        assert_eq!(preview.commit(&engine, &[id], "fixture")?, 1);
        assert!(engine.read(|db| Ok(db.article(id)?.hidden))?);
        engine.write(|db| Ok(db.undo()?))?;
        assert!(!engine.read(|db| Ok(db.article(id)?.hidden))?);

        let file = root.path().join("import.opml");
        let path = file.to_str().unwrap();
        let fixture = |name: &str| {
            format!(
                "<opml version=\"2.0\"><head><title>Fixture</title></head><body><outline text=\"{name}\" xmlUrl=\"https://import-plan.invalid/{name}\" /></body></opml>",
            )
        };
        fs::write(&file, fixture("before"))?;
        let mut backend = Backend::new(engine.clone());
        backend.action("import_preview", &[], None, path)?;
        fs::write(&file, fixture("after"))?;
        backend.action("import", &[], None, path)?;
        let feeds = engine.read(|db| Ok(db.feeds()?))?;
        assert!(feeds.iter().any(|feed| feed.url.ends_with("/before")));
        assert!(!feeds.iter().any(|feed| feed.url.ends_with("/after")));
        assert!(backend.action("import", &[], None, path).is_err());
        Ok(())
    }
}
