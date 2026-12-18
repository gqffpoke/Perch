use super::*;
use crate::{Change, Entry, Feed};
use std::time::Instant;

fn story(i: i64) -> Entry {
    Entry {
        external_id: Some(i.to_string()),
        title: format!("Story {i:03}"),
        url: format!("https://example.invalid/article/{i}"),
        summary: "trailing summary".into(),
        body: "contains 京都 and the word story".into(),
        published: Some(i * 90),
        ..Entry::default()
    }
}

fn profile() -> (tempfile::TempDir, Store, i64, i64) {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("perch.db")).unwrap();
    let feeds = ["Original", "Syndicated"].map(|name| {
        db.add_feed(&Feed {
            title: name.into(),
            url: format!("https://example.invalid/{name}/rss"),
            ..Feed::default()
        })
        .unwrap()
    });
    (dir, db, feeds[0], feeds[1])
}

#[test]
fn snapshot_order_and_membership_survive_edits_ingest_and_representative_change() {
    let (dir, writer, f1, f2) = profile();
    for i in 1..=96 {
        writer.ingest(f1, &[story(i)], i * 100).unwrap();
    }
    let url = story(80).url;
    let syndicated = Entry {
        title: "Alt text at start of view".into(),
        published: Some(0),
        ..story(80)
    };
    assert_eq!(syndicated.url, url);
    let target = writer
        .ingest(f2, &[syndicated], 97 * 100)
        .unwrap()
        .new_sources[0];
    let original = writer
        .entries(target)
        .unwrap()
        .into_iter()
        .find(|e| e.feed_id == f1)
        .unwrap();
    let alternative = writer
        .entries(target)
        .unwrap()
        .into_iter()
        .find(|e| e.feed_id == f2)
        .unwrap();
    writer.choose_source(original.id).unwrap();

    let reader = Store::reader(dir.path().join("perch.db")).unwrap();
    let flag = AtomicBool::new(false);
    let opts = SearchOptions {
        search: "is:unread".into(),
        ascending: true,
        ..Default::default()
    };
    let mut views = Vec::new();
    for kind in ["fetched", "title", "score", "published", "updated", "feed"] {
        let options = SearchOptions {
            sort: kind.into(),
            ..opts.clone()
        };
        let view = reader.snapshot(&options, Arc::default()).unwrap();
        let reference = reader
            .list(&options)
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect::<Vec<_>>();
        assert_eq!(view.total(), 96, "{kind}");
        assert_eq!(view.ids(0..usize::MAX, &flag).unwrap(), reference, "{kind}");
        assert_eq!(
            view.position(target).unwrap(),
            reference.iter().position(|id| *id == target)
        );
        views.push((options, view, reference));
    }

    let changed = 79;
    writer
        .change(&[changed], &Change::Read(true), 10000)
        .unwrap();
    let added = writer.ingest(f1, &[story(99)], 10000).unwrap().new[0];
    writer
        .ingest(
            f1,
            &[Entry {
                title: "Revised title".into(),
                published: Some(2),
                ..story(80)
            }],
            10200,
        )
        .unwrap();
    writer.choose_source(alternative.id).unwrap();
    writer
        .apply_effects(
            &[(
                target,
                perch_core::Effects {
                    score: -25,
                    ..Default::default()
                },
            )],
            10201,
            false,
        )
        .unwrap();

    for (options, view, reference) in views {
        let assembled = (0..view.total())
            .step_by(9)
            .rev()
            .flat_map(|n| view.page(&reader, n, 9, &flag).unwrap())
            .collect::<Vec<_>>();
        let mut assembled = assembled;
        assembled.sort_by_key(|slot| slot.index);
        assert_eq!(
            assembled.iter().map(|s| s.article.id).collect::<Vec<_>>(),
            reference
        );
        assert!(
            assembled
                .iter()
                .any(|slot| slot.article.id == changed && slot.article.read_at.is_some())
        );
        let target_now = &assembled[view.position(target).unwrap().unwrap()].article;
        assert_eq!(target_now.entry.title, "Revised title");
        assert_eq!(target_now.score, -25);
        assert_eq!(view.position(added).unwrap(), None);
        let rebuilt = reader.snapshot(&options, Arc::default()).unwrap();
        assert!(rebuilt.position(added).unwrap().is_some());
        assert_eq!(rebuilt.position(changed).unwrap(), None);
        assert_eq!(rebuilt.total(), 96);
        if options.sort == "published" {
            let mut time = None;
            view.visit_keys(0..view.total(), &flag, |_, id, cutoff| {
                if id == target {
                    time = Some(cutoff);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(time, Some(80 * 90));
            assert_eq!(
                rebuilt.page(&reader, 0, 2, &flag).unwrap()[0].article.id,
                target
            );
        }
    }

    // No view pins a WAL reader. TRUNCATE may complete while this view lives.
    let view = reader.snapshot(&opts, Arc::default()).unwrap();
    writer
        .change(&[target], &Change::Star(true), 10202)
        .unwrap();
    let busy: i64 = writer
        .db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
        .unwrap();
    assert_eq!(busy, 0);
    assert_eq!(view.total(), 96);
}

#[test]
fn holes_are_not_replaced_and_status_cancellation_has_no_side_effects() {
    let (_dir, db, feed, _) = profile();
    let ids = db
        .ingest(feed, &[story(1), story(2), story(3)], 100)
        .unwrap()
        .new;
    let flag = Arc::new(AtomicBool::new(false));
    let options = SearchOptions {
        search: "title:story (body:京都 OR summary:unknown)".into(),
        limit: Some(1),
        before: Some((i64::MIN, i64::MIN)),
        ..Default::default()
    };
    assert!(db.list(&options).unwrap().is_empty());
    let view = db.snapshot(&options, flag.clone()).unwrap();
    assert_eq!(view.total(), 3, "browse freezes the full result");
    let first = view.page(&db, 0, 1, &flag).unwrap().remove(0);
    assert_eq!(first.article.matched, ["title", "body"]);
    assert!(first.article.entry.body.is_empty());

    db.delete(&[ids[1]], false).unwrap();
    let page = view.page(&db, 1, 2, &flag).unwrap();
    assert_eq!(page[0].index, 1);
    assert_eq!(page[0].article.id, ids[1]);
    assert!(page[0].removed);
    assert_eq!(page[1].index, 2);
    assert_eq!(page[1].article.id, ids[0]);
    assert!(!page[1].removed);
    assert_eq!(view.ids(0..5, &flag).unwrap(), [ids[2], ids[1], ids[0]]);
    let error = view.visit_ids(0..3, &flag, |_, _| {
        flag.store(true, Ordering::Release);
        Ok(())
    });
    assert!(matches!(error, Err(Error::Cancelled)));
    assert!(matches!(
        db.snapshot(&options, flag.clone()),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        view.page(&db, 0, 100, &flag),
        Err(Error::Cancelled)
    ));
    flag.store(false, Ordering::Release);
    assert!(view.page(&db, 0, MAX_PAGE + 1, &flag).is_err());
    let revised = SearchOptions {
        before: None,
        limit: None,
        ..options
    };
    assert_eq!(
        db.query_ids(&revised, flag.clone()).unwrap(),
        [ids[2], ids[0]]
    );
    assert_eq!(db.query_count(&revised).unwrap(), 2);
    let limited = SearchOptions {
        limit: Some(1),
        search: "is:unread".into(),
        ..revised
    };
    assert_eq!(db.query_count(&limited).unwrap(), 1);
}

#[test]
fn published_sort_distinguishes_absent_from_minimum_and_pages_ties() {
    let (_dir, db, feed, _) = profile();
    let entries: Vec<_> = [Some(i64::MIN), None, Some(4), Some(4), None]
        .into_iter()
        .enumerate()
        .map(|(i, published)| Entry {
            published,
            ..story(i as i64)
        })
        .collect();
    let ids = db.ingest(feed, &entries, 100).unwrap().new;
    for ascending in [false, true] {
        let mut expected = vec![ids[0], ids[2], ids[3], ids[1], ids[4]];
        if !ascending {
            expected.reverse();
        }
        let mut options = SearchOptions {
            ascending,
            sort: "published".into(),
            limit: Some(2),
            ..Default::default()
        };
        assert_eq!(
            db.snapshot(&options, Arc::default())
                .unwrap()
                .ids(0..5, &AtomicBool::default())
                .unwrap(),
            expected
        );
        let mut seen = Vec::new();
        loop {
            let page = db.query_ids(&options, Arc::default()).unwrap();
            let Some(last) = page.last() else { break };
            options.before = Some((0, *last));
            seen.extend(page);
            assert!(seen.len() <= expected.len(), "keyset cursor must advance");
        }
        assert_eq!(seen, expected);
    }
}

#[test]
fn batches_preserve_order_fields_and_filtered_cutoff_across_tail() {
    let (_dir, db, feed, _) = profile();
    let n = 2 * INSERT_CHUNK + 37;
    let entries = (0..n)
        .map(|i| Entry {
            published: Some((i / 9) as i64),
            ..story(i as i64)
        })
        .collect::<Vec<_>>();
    let ids = db.ingest(feed, &entries, 100).unwrap().new;
    let options = SearchOptions {
        search: "title:story body:京都".into(),
        sort: "published".into(),
        ..Default::default()
    };
    let view = db.snapshot(&options, Arc::default()).unwrap();
    let flag = AtomicBool::default();
    assert_eq!(view.total(), n);
    let expected = ids.iter().rev().copied().collect::<Vec<_>>();
    assert_eq!(view.ids(0..n, &flag).unwrap(), expected);
    assert_eq!(
        view.page(&db, n - 1, 1, &flag).unwrap()[0].article.matched,
        ["title", "body"]
    );
    let reference = expected[INSERT_CHUNK];
    let cutoff = view.cutoff(reference).unwrap().unwrap();
    let middle = 13..(n - 14);
    let mut filtered = Vec::new();
    view.visit_filtered_ids(
        middle.clone(),
        Some((reference, cutoff)),
        &flag,
        |rank, id| {
            filtered.push((rank, id));
            Ok(())
        },
    )
    .unwrap();
    let expected = expected
        .iter()
        .copied()
        .enumerate()
        .filter(|(rank, id)| {
            middle.contains(rank)
                && *id != reference
                && db.article(*id).unwrap().entry.published.unwrap() < cutoff
        })
        .collect::<Vec<_>>();
    assert_eq!(filtered, expected);
    flag.store(true, Ordering::Release);
    assert!(matches!(
        view.visit_filtered_ids(0..n, Some((reference, cutoff)), &flag, |_, _| Ok(())),
        Err(Error::Cancelled)
    ));
}

#[test]
fn simple_preflight_uses_one_live_projection_and_matches_strict_plan() {
    let (dir, db, feed, _) = profile();
    let ids = db
        .ingest(feed, &[story(1), story(2), story(3)], 100)
        .unwrap()
        .new;
    db.change(&[ids[0]], &Change::Read(true), -900).unwrap();
    db.change(&[ids[1]], &Change::Star(false), 0).unwrap();
    db.delete(&[ids[2]], false).unwrap();
    let reader = Store::reader(dir.path().join("perch.db")).unwrap();
    for change in [
        Change::Read(true),
        Change::Read(false),
        Change::Star(false),
        Change::Later(true),
        Change::Hide(true),
    ] {
        let expected = reader.plan_change(&ids[..2], &change, 120).unwrap();
        let (live, fast) = reader
            .plan_live_simple_change(
                vec![ids[1], ids[2], ids[0], ids[0]],
                &change,
                120,
                Arc::default(),
            )
            .unwrap();
        assert_eq!(live, &ids[..2]);
        assert_eq!(fast, Some(expected));
        assert_eq!(db.article(ids[0]).unwrap().read_at, Some(-900));
        assert!(!db.article(ids[1]).unwrap().read_later);
    }
    let input = vec![ids[1], ids[2], ids[0]];
    assert_eq!(
        reader
            .plan_live_simple_change(input.clone(), &Change::HideRead, 0, Arc::default())
            .unwrap(),
        (input, None)
    );
    assert!(matches!(
        reader.plan_live_simple_change(
            ids,
            &Change::Read(true),
            0,
            Arc::new(AtomicBool::new(true))
        ),
        Err(Error::Cancelled)
    ));
}

#[test]
fn staged_write_batches_dedup_and_reject_missing_targets_atomically() {
    let (_dir, db, feed, _) = profile();
    let ids = db
        .ingest(feed, &[story(1), story(2), story(3)], 100)
        .unwrap()
        .new;
    db.delete(&[ids[2]], false).unwrap();
    let mut duplicates = vec![ids[0]; 4096 * 2 + 16];
    duplicates.extend([ids[1], ids[2]]);
    assert!(db.change(&duplicates, &Change::Star(true), 101).is_err());
    assert!(!db.article(ids[0]).unwrap().starred);
    assert!(!db.article(ids[1]).unwrap().starred);
    duplicates.pop();
    assert_eq!(db.change(&duplicates, &Change::Star(true), 102).unwrap(), 2);
    assert_eq!(db.undo().unwrap(), 2);
    assert!(!db.article(ids[0]).unwrap().starred);
    assert!(!db.article(ids[1]).unwrap().starred);
}

#[test]
fn compact_snapshot_respects_archived_and_representative_membership() {
    let (_dir, db, live, archived) = profile();
    let pub_id = db.ingest(live, &[story(1)], 200).unwrap().new[0];
    let old_id = db.ingest(archived, &[story(2)], 300).unwrap().new[0];
    assert_eq!(
        db.ingest(archived, &[story(1)], 400).unwrap().new_sources,
        [pub_id]
    );
    db.remove_feed(archived, false).unwrap();
    db.change(&[old_id], &Change::Star(true), 401).unwrap();
    assert_eq!(db.unread_targets(None, Arc::default()).unwrap(), [pub_id]);
    assert_eq!(
        db.unread_targets(Some(live), Arc::default()).unwrap(),
        [pub_id]
    );
    assert!(
        db.unread_targets(Some(archived), Arc::default())
            .unwrap()
            .is_empty()
    );
    let cancel = AtomicBool::default();
    for (search, expected) in [
        ("", vec![pub_id]),
        ("is:unread", vec![pub_id]),
        ("is:archived", vec![old_id, pub_id]),
        ("is:starred", vec![old_id]),
    ] {
        let options = SearchOptions {
            sort: "published".into(),
            search: search.into(),
            ..Default::default()
        };
        let view = db.snapshot(&options, Arc::default()).unwrap();
        assert_eq!(
            view.ids(0..view.total(), &cancel).unwrap(),
            expected,
            "{search}"
        );
        assert_eq!(
            db.query_ids(&options, Arc::default()).unwrap(),
            expected,
            "{search}"
        );
    }
}

#[test]
fn dense_and_sparse_tag_pages_keep_exact_ids_and_field_explanations() {
    let (_dir, db, feed, _) = profile();
    let entries = (0..40).map(story).collect::<Vec<_>>();
    let ids = db.ingest(feed, &entries, 100).unwrap().new;
    let every_other = ids.iter().step_by(2).copied().collect::<Vec<_>>();
    db.change(
        &every_other,
        &Change::AddTag("Ｆｒｅｑｕｅｎｔ".into()),
        100,
    )
    .unwrap();
    db.change(&[ids[7]], &Change::AddTag("rare".into()), 100)
        .unwrap();
    db.change(&[ids[38]], &Change::Hide(true), 100).unwrap();
    for (q, expected) in [
        ("tag:Frequent", vec![ids[36], ids[34], ids[32], ids[30]]),
        ("tag:rare", vec![ids[7]]),
        ("tag:not-used", vec![]),
    ] {
        let options = SearchOptions {
            search: q.into(),
            limit: Some(4),
            ..Default::default()
        };
        let found = db.list(&options).unwrap();
        assert_eq!(found.iter().map(|a| a.id).collect::<Vec<_>>(), expected);
        assert!(found.iter().all(|a| a.matched == ["tag"]));
        assert_eq!(db.query_ids(&options, Arc::default()).unwrap(), expected);
        assert_eq!(db.query_count(&options).unwrap(), expected.len());
        let snap = db.snapshot(&options, Arc::default()).unwrap();
        let page = snap.page(&db, 0, 4, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            page.iter().map(|s| s.article.id).collect::<Vec<_>>(),
            expected
        );
        assert!(page.iter().all(|s| s.article.matched == ["tag"]));
    }
}

/// Optional repeatable microbenchmark against the marked synthetic fixture.
/// Times are storage-only, not launch or keypress-to-render measurements.
#[test]
#[ignore = "requires a marked synthetic release benchmark fixture"]
fn snapshot_cost_on_large_fixture() {
    let path = std::path::PathBuf::from(std::env::var_os("PERCH_SNAPSHOT_BENCH").unwrap());
    assert!(
        path.parent().unwrap().join("PERCH-SYNTHETIC").is_file(),
        "use only the synthetic fixture"
    );
    let db = Store::reader(path).unwrap();
    assert!(db.stats().unwrap().articles >= 300_000);
    let cancel = AtomicBool::default();
    let view_options = SearchOptions {
        search: "is:unread".into(),
        ..Default::default()
    };
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut sizes = (0, 0, 0);
    for iteration in 0..=20 {
        let t0 = Instant::now();
        let view = db.snapshot(&view_options, Arc::default()).unwrap();
        let t1 = Instant::now();
        let head = view.page(&db, 0, 50, &cancel).unwrap();
        let t2 = Instant::now();
        let tail = view
            .page(&db, view.total().saturating_sub(50), 50, &cancel)
            .unwrap();
        let t3 = Instant::now();
        let first = view.page(&db, 0, 50, &cancel).unwrap();
        let t4 = Instant::now();
        let ids = view.ids(0..view.total(), &cancel).unwrap();
        let t5 = Instant::now();
        assert_eq!(head, first);
        assert_eq!(ids[0], first[0].article.id);
        assert_eq!(ids.last().copied(), tail.last().map(|r| r.article.id));
        if iteration == 0 {
            let pages: i64 = view
                .db
                .query_row("PRAGMA page_count", [], |row| row.get(0))
                .unwrap();
            let size: i64 = view
                .db
                .query_row("PRAGMA page_size", [], |row| row.get(0))
                .unwrap();
            sizes = (
                view.total(),
                pages * size,
                ids.capacity() * std::mem::size_of::<i64>(),
            );
        } else {
            for (record, span) in
                samples
                    .iter_mut()
                    .zip([t1 - t0, t2 - t1, t3 - t2, t4 - t3, t5 - t4])
            {
                record.push(span.as_secs_f64() * 1000.0);
            }
        }
    }
    println!(
        "frozen rows={} scratch bytes={} ID Vec capacity bytes={}",
        sizes.0, sizes.1, sizes.2
    );
    for (label, run) in ["build", "head50", "tail50", "return50", "collect ids"]
        .into_iter()
        .zip(&mut samples)
    {
        run.sort_by(f64::total_cmp);
        println!(
            "{label}: n={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            run.len(),
            run[9],
            run[18],
            run[19]
        );
    }
}

#[test]
#[ignore = "requires a marked synthetic release benchmark fixture"]
fn indexed_and_sorted_head_cost_on_large_fixture() {
    let path = std::path::PathBuf::from(std::env::var_os("PERCH_SNAPSHOT_BENCH").unwrap());
    assert!(path.parent().unwrap().join("PERCH-SYNTHETIC").is_file());
    let db = Store::reader(&path).unwrap();
    let n = db.stats().unwrap().articles;
    assert!(n >= 300_000);
    for (kind, search) in [
        ("published", ""),
        ("title", ""),
        ("feed", ""),
        ("fetched", "tag:frequent"),
        ("fetched", "tag:unassigned"),
    ] {
        let options = SearchOptions {
            sort: kind.into(),
            search: search.into(),
            limit: Some(50),
            ..Default::default()
        };
        let mut samples = Vec::new();
        let mut first = None;
        for run in 0..=20 {
            let start = Instant::now();
            let items = db.list(&options).unwrap();
            let duration = start.elapsed().as_secs_f64() * 1000.0;
            let ids = items.into_iter().map(|a| a.id).collect::<Vec<_>>();
            if run == 0 {
                first = Some(ids);
            } else {
                assert_eq!(Some(ids), first);
                samples.push(duration);
            }
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "corpus={n} {kind} {search:?}: n={} rows={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            samples.len(),
            first.unwrap().len(),
            samples[9],
            samples[18],
            samples[19]
        );
    }
}

#[test]
fn progressive_prefix_and_tail_share_read_time_despite_concurrent_writer() -> crate::Result<()> {
    use crate::{Change, Entry, Feed, SearchOptions, Store};
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("progress.db");
    let writer = Store::open(&path)?;
    let f = writer.add_feed(&Feed {
        url: "https://progress.invalid/feed".into(),
        ..Default::default()
    })?;
    let ids = writer
        .ingest(
            f,
            &["a", "b", "c", "d"].map(|title| Entry {
                title: title.into(),
                external_id: Some(title.into()),
                url: format!("https://progress.invalid/{title}"),
                ..Default::default()
            }),
            1,
        )?
        .new;
    let alternate = writer.add_feed(&Feed {
        url: "https://progress.invalid/alternate".into(),
        ..Default::default()
    })?;
    writer.ingest(
        alternate,
        &[Entry {
            title: "Alternate".into(),
            url: "https://progress.invalid/a".into(),
            ..Default::default()
        }],
        1,
    )?;
    let another = writer
        .entries(ids[0])?
        .into_iter()
        .find(|e| e.feed_id == alternate)
        .unwrap()
        .id;
    let reader = Store::reader(&path)?;
    let mut prefix = Vec::new();
    let stop = std::sync::Arc::default();
    let list = reader.snapshot_progressive(
        &SearchOptions {
            sort: "title".into(),
            ascending: true,
            ..Default::default()
        },
        stop,
        2,
        |page| {
            assert_eq!(
                page.iter().map(|r| r.article.id).collect::<Vec<_>>(),
                ids[..2]
            );
            assert!(
                page.iter()
                    .all(|r| !r.removed && r.article.read_at.is_none())
            );
            prefix = page;
            writer.change(&ids[0..1], &Change::Read(true), 2)?;
            writer.choose_source(another)?;
            writer.ingest(
                f,
                &[Entry {
                    title: "0 new".into(),
                    external_id: Some("new".into()),
                    ..Default::default()
                }],
                2,
            )?;
            writer.ingest(
                f,
                &[Entry {
                    title: "z".into(),
                    external_id: Some("b".into()),
                    ..Default::default()
                }],
                3,
            )?;
            Ok(())
        },
    )?;
    assert_eq!(list.ids(0..8, &Default::default())?, ids);
    assert_eq!(prefix[1].article.entry.title, "b");
    let refreshed = reader.refresh_snapshot_rows(&prefix, &Default::default())?;
    assert_eq!(refreshed[0].article.read_at, Some(2));
    assert_eq!(writer.article(ids[0])?.entry.feed_id, alternate);
    assert_eq!(refreshed[0].article.entry.feed_id, f);
    assert_eq!(refreshed[1].article.entry.title, "z");
    assert_eq!(
        refreshed.iter().map(|r| r.index).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(list.page(&reader, 0, 2, &Default::default())?, refreshed);
    // A completed scratch list must not retain a read transaction on the
    // profile WAL, even while we keep using the final frozen ordinals.
    let check = rusqlite::Connection::open(&path)?;
    let busy: i64 = check.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    assert_eq!(busy, 0);
    assert_eq!(list.total(), 4);
    Ok(())
}

#[test]
fn progressive_short_empty_and_cancel_are_disjoint_outcomes() -> crate::Result<()> {
    use crate::{Entry, Error, Feed, SearchOptions, Store};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("empty.db");
    let db = Store::open(path)?;
    let mut calls = 0;
    let empty = db.snapshot_progressive(&SearchOptions::default(), Arc::default(), 20, |rows| {
        calls += 1;
        assert!(rows.is_empty());
        Ok(())
    })?;
    assert_eq!(calls, 1);
    assert_eq!(empty.total(), 0);
    let f = db.add_feed(&Feed {
        url: "https://progress.invalid/feed".into(),
        ..Default::default()
    })?;
    db.ingest(
        f,
        &[Entry {
            title: "sample".into(),
            ..Default::default()
        }],
        1,
    )?;
    let cancel = Arc::new(AtomicBool::new(false));
    let result = db.snapshot_progressive(&SearchOptions::default(), cancel.clone(), 20, |rows| {
        assert_eq!(rows.len(), 1);
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(
        db.snapshot(&SearchOptions::default(), Arc::default())?
            .total(),
        1
    );
    Ok(())
}

#[test]
fn bounded_build_distinguishes_timeout_space_and_operator_stop() -> crate::Result<()> {
    use super::SnapshotBudget;
    use crate::{Error, SearchOptions, Store};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::Duration,
    };
    let d = tempfile::tempdir()?;
    let db = Store::open(d.path().join("quota.db"))?;
    let opt = SearchOptions::default();
    let late = db.snapshot_build(
        &opt,
        Arc::default(),
        1,
        |_| panic!("no prefix on immediate timeout"),
        SnapshotBudget {
            duration: Duration::ZERO,
            pages: 65536,
        },
        false,
    );
    assert!(matches!(late, Err(Error::SnapshotTimeout)));
    let stopped = db.snapshot_build(
        &opt,
        Arc::new(AtomicBool::new(true)),
        1,
        |_| panic!("no prefix after cancel"),
        SnapshotBudget {
            duration: Duration::ZERO,
            pages: 1,
        },
        false,
    );
    assert!(matches!(stopped, Err(Error::Cancelled)));
    let full = db.snapshot_build(
        &opt,
        Arc::default(),
        1,
        |_| panic!("no prefix without scratch capacity"),
        SnapshotBudget {
            duration: Duration::from_secs(3),
            pages: 1,
        },
        false,
    );
    assert!(matches!(full, Err(Error::SnapshotSpace)));
    Ok(())
}

#[test]
fn progressive_scopes_and_searches_match_independent_order_oracle() -> crate::Result<()> {
    use crate::{Change, Entry, Feed, SearchOptions, Store};
    use std::sync::Arc;
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path().join("cases.db"))?;
    let a = db.add_feed(&Feed {
        url: "https://p4.invalid/a".into(),
        title: "alpha".into(),
        folder: "Root/A".into(),
        ..Default::default()
    })?;
    let b = db.add_feed(&Feed {
        url: "https://p4.invalid/b".into(),
        title: "beta".into(),
        folder: "Root/B".into(),
        ..Default::default()
    })?;
    let c = db.add_feed(&Feed {
        url: "https://p4.invalid/c".into(),
        title: "former".into(),
        ..Default::default()
    })?;
    let entry = |ext: &str, title: &str, body: &str| Entry {
        external_id: Some(ext.into()),
        url: format!("https://p4.invalid/{ext}"),
        title: title.into(),
        body: body.into(),
        ..Default::default()
    };
    let first = db.ingest(a, &[entry("1", "Ａ惑", "small")], 1)?.new[0];
    let second = db.ingest(b, &[entry("2", "B", "銀河")], 2)?.new[0];
    let gone = db.ingest(c, &[entry("3", "Old", "archived")], 3)?.new[0];
    let hidden = db.ingest(a, &[entry("4", "Hide", "hidden")], 4)?.new[0];
    db.ingest(b, &[entry("1", "extra", "matched across deliveries")], 5)?;
    db.remove_feed(c, false)?;
    db.change(&[hidden], &Change::Hide(true), 6)?;
    let saved = [("needle".to_string(), "title:惑 OR body:銀河".to_string())].into();
    for (options, oracle) in [
        (SearchOptions::default(), vec![second, first]),
        (
            SearchOptions {
                search: "title:/^B$/".into(),
                ..Default::default()
            },
            vec![second],
        ),
        (
            SearchOptions {
                search: "NOT title:B".into(),
                ..Default::default()
            },
            vec![first],
        ),
        (
            SearchOptions {
                search: "feed:alpha body:matched".into(),
                ..Default::default()
            },
            vec![],
        ),
        (
            SearchOptions {
                search: "feed:beta body:matched".into(),
                ..Default::default()
            },
            vec![first],
        ),
        (
            SearchOptions {
                search: "folder:\"ROOT/A\" body:matched".into(),
                ..Default::default()
            },
            vec![],
        ),
        (
            SearchOptions {
                search: "folder:\"Root/B\" body:matched".into(),
                ..Default::default()
            },
            vec![first],
        ),
        (
            SearchOptions {
                search: "search:needle".into(),
                saved,
                ..Default::default()
            },
            vec![second, first],
        ),
        (
            SearchOptions {
                search: "is:hidden".into(),
                ..Default::default()
            },
            vec![hidden],
        ),
        (
            SearchOptions {
                search: "is:archived".into(),
                ..Default::default()
            },
            vec![gone],
        ),
        (
            SearchOptions {
                feed_id: Some(b),
                ..Default::default()
            },
            vec![second, first],
        ),
        (
            SearchOptions {
                search: "folder:\"ＲＯＯＴ\"".into(),
                sort: "title".into(),
                ascending: true,
                ..Default::default()
            },
            vec![second, first],
        ),
    ] {
        let level = db.snapshot_progressive(&options, Arc::default(), 1, |rows| {
            assert!(
                rows.iter()
                    .map(|r| r.article.id)
                    .eq(oracle.iter().take(1).copied()),
                "{options:?}"
            );
            Ok(())
        })?;
        assert_eq!(
            level.ids(0..10, &Default::default())?,
            oracle,
            "{options:?}"
        );
    }
    Ok(())
}

#[test]
fn early_prefix_is_not_a_complete_snapshot_when_scratch_fills() -> crate::Result<()> {
    use super::SnapshotBudget;
    use crate::{Entry, Error, Feed, SearchOptions, Store};
    use std::{sync::Arc, time::Duration};
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path().join("scratch.db"))?;
    let source = db.add_feed(&Feed {
        url: "https://quota.invalid/feed".into(),
        ..Default::default()
    })?;
    let entries: Vec<_> = (0..1024)
        .map(|i| Entry {
            external_id: Some(i.to_string()),
            title: format!("generated {i}"),
            ..Default::default()
        })
        .collect();
    db.ingest(source, &entries, 1)?;
    let mut early = false;
    let result = db.snapshot_build(
        &SearchOptions::default(),
        Arc::default(),
        1,
        |prefix| {
            early = true;
            assert_eq!(prefix[0].index, 0);
            assert_eq!(prefix[0].article.id, 1024);
            Ok(())
        },
        SnapshotBudget {
            duration: Duration::from_secs(10),
            pages: 3,
        },
        false,
    );
    assert!(early);
    assert!(matches!(result, Err(Error::SnapshotSpace)));
    let (_, timing) =
        db.snapshot_progressive_profiled(&SearchOptions::default(), Arc::default(), 1, |_| Ok(()))?;
    assert!(timing.prepare <= timing.first_match.unwrap());
    assert!(timing.first_match.unwrap() <= timing.prefix_ready.unwrap());
    assert!(timing.prefix_ready.unwrap() <= timing.scan && timing.scan <= timing.total);
    Ok(())
}

#[test]
fn sqlite_scratch_open_failure_never_publishes_a_prefix_and_can_retry() -> crate::Result<()> {
    use super::SCRATCH_PATH;
    use crate::{Error, SearchOptions, Store};
    use std::sync::Arc;

    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path().join("profile.db"))?;
    let blocked = temp.path().join("file-not-directory");
    std::fs::write(&blocked, b"fixture")?;
    SCRATCH_PATH.with(|path| *path.borrow_mut() = Some(blocked.join("cannot-open.db")));
    let error = db.snapshot_progressive(&SearchOptions::default(), Arc::default(), 1, |_| {
        panic!("an unopened scratch database cannot publish a range")
    });
    assert!(
        matches!(error, Err(Error::Sql(rusqlite::Error::SqliteFailure(e, _)))
        if e.code == rusqlite::ErrorCode::CannotOpen)
    );
    assert_eq!(std::fs::read(&blocked)?, b"fixture");
    let ready = db.snapshot_progressive(&SearchOptions::default(), Arc::default(), 1, |rows| {
        assert!(rows.is_empty());
        Ok(())
    })?;
    assert_eq!(ready.total(), 0);
    Ok(())
}

#[test]
fn dense_exact_title_probe_does_not_replace_predicate_verification() -> crate::Result<()> {
    use crate::{Entry, Feed, SearchOptions, Store};
    use std::sync::Arc;
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path().join("dense.db"))?;
    let f = db.add_feed(&Feed {
        url: "https://dense.invalid/feed".into(),
        ..Default::default()
    })?;
    let data = (0..160)
        .map(|i| Entry {
            title: if i % 4 != 0 {
                format!("Ｄａｉｌｙ {i}")
            } else {
                format!("Other {i}")
            },
            body: if i % 4 == 0 {
                "daily".into()
            } else {
                String::new()
            },
            external_id: Some(i.to_string()),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let ids = db.ingest(f, &data, 0)?.new;
    let want = ids
        .into_iter()
        .enumerate()
        .rev()
        .filter_map(|(i, id)| (i % 4 != 0).then_some(id))
        .collect::<Vec<_>>();
    let list = db.snapshot_progressive(
        &SearchOptions {
            search: "title:daily".into(),
            ..Default::default()
        },
        Arc::default(),
        8,
        |prefix| {
            assert!(
                prefix
                    .iter()
                    .map(|r| r.article.id)
                    .eq(want.iter().take(8).copied())
            );
            assert!(prefix.iter().all(|r| r.article.matched == ["title"]));
            Ok(())
        },
    )?;
    assert_eq!(list.ids(0..200, &Default::default())?, want);
    Ok(())
}

#[test]
fn mostly_missing_publication_dates_match_full_sort() {
    let (_dir, db, feed, _) = profile();
    let entries = (0..700)
        .map(|i| Entry {
            published: (i % 5 == 0).then_some(i),
            ..story(i)
        })
        .collect::<Vec<_>>();
    db.ingest(feed, &entries, 303).unwrap();
    for ascending in [true, false] {
        let mut options = SearchOptions {
            ascending,
            sort: "published".into(),
            ..Default::default()
        };
        options.limit = None;
        let all = db.list(&options).unwrap();
        assert_eq!(all.len(), 700);
        options.limit = Some(50);
        assert_eq!(
            db.list(&options)
                .unwrap()
                .iter()
                .map(|a| a.id)
                .collect::<Vec<_>>(),
            all.iter().take(50).map(|a| a.id).collect::<Vec<_>>()
        );
    }
}
