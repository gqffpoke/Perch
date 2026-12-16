use perch_core::*;
use proptest::prelude::*;
use serde_json::json;

fn rule(id: &str, condition: &str, actions: Vec<Action>) -> Rule {
    Rule {
        id: id.into(),
        name: id.into(),
        condition: condition.into(),
        enabled: true,
        on: vec![Trigger::NewArticle, Trigger::Manual],
        actions,
    }
}
fn docs() -> [Document; 2] {
    [
        Document {
            feed: "A".into(),
            title: "Tokyo".into(),
            score: 1,
            ..Default::default()
        },
        Document {
            feed: "B".into(),
            title: "Kyoto".into(),
            score: 5,
            ..Default::default()
        },
    ]
}

#[test]
fn immutable_article_snapshot_and_delivery_conjunctions() {
    let rules = RuleSet::compile(&[
        rule("cross", "feed:A title:Kyoto", vec![Action::Hide]),
        rule(
            "same",
            "feed:B title:Kyoto",
            vec![Action::Star, Action::AddScore { value: 10 }],
        ),
        rule(
            "snapshot",
            "is:starred OR score:>=10",
            vec![Action::MarkRead],
        ),
        rule("once", "is:unread", vec![Action::AddScore { value: 2 }]),
    ])
    .unwrap();
    let fx = rules
        .evaluate(&docs(), &Manual::default(), Trigger::NewArticle, 17)
        .unwrap();
    assert!(!fx.hidden && fx.starred && !fx.read);
    assert_eq!(fx.score, 17);
    assert_eq!(fx.matched, ["same", "once"]);
    assert_eq!(fx.reasons[0].source_index, 1);
    assert_eq!(fx.reasons[1].source_index, 0);
}

#[test]
fn stop_is_immediate_and_suppression_cannot_be_reversed() {
    let rules = RuleSet::compile(&[
        rule(
            "first",
            "Tokyo",
            vec![Action::Hide, Action::SuppressNotification],
        ),
        rule(
            "stop",
            "Kyoto",
            vec![
                Action::Unhide,
                Action::Notify,
                Action::StopProcessing,
                Action::Star,
            ],
        ),
        rule("unreachable", "Tokyo", vec![Action::MarkRead]),
    ])
    .unwrap();
    let result = rules
        .evaluate(&docs(), &Manual::default(), Trigger::NewArticle, 0)
        .unwrap();
    assert!(result.notify && result.suppressed);
    assert!(!result.hidden && !result.starred && !result.read);
    assert_eq!(result.reasons[1].actions.len(), 3);
    assert_eq!(result.matched, ["first", "stop"]);
}

#[test]
fn manual_priority_and_reset_to_automatic_classification() {
    let rules = RuleSet::compile(&[
        rule(
            "auto",
            "Tokyo",
            vec![
                Action::AddTag {
                    tag: "release".into(),
                },
                Action::RemoveTag {
                    tag: "my tag".into(),
                },
                Action::Hide,
                Action::MarkRead,
                Action::Star,
                Action::RemoveReadLater,
                Action::Notify,
            ],
        ),
        rule(
            "sees-explicit",
            "tag:\"my tag\" is:read_later",
            vec![Action::AddScore { value: 4 }],
        ),
    ])
    .unwrap();
    let manual = Manual {
        read: Some(false),
        starred: Some(false),
        hidden: Some(false),
        read_later: Some(true),
        tags: [("RELEASE".into(), false), ("my tag".into(), true)].into(),
    };
    let state = rules
        .evaluate(&docs(), &manual, Trigger::NewArticle, 42)
        .unwrap();
    assert!(!state.read && !state.starred && !state.hidden && state.read_later);
    assert_eq!(state.tags, ["my tag"]);
    assert_eq!(state.score, 9);
    assert!(state.notify && !state.suppressed);
    let automatic = rules
        .evaluate(&docs(), &Manual::default(), Trigger::NewArticle, 42)
        .unwrap();
    assert!(automatic.read && automatic.starred && automatic.hidden && !automatic.read_later);
    assert_eq!(automatic.tags, ["release"]);
    assert!(automatic.notify && automatic.suppressed);
}

#[test]
fn reapplying_prunes_previous_derived_state_only() {
    let mut sources = docs();
    sources[0].tags.push("old-auto-tag".into());
    sources[0].hidden = true;
    sources[0].read_at = Some(1234);
    sources[0].starred = true;
    sources[0].read_later = true;
    let rules = RuleSet::compile(&[
        rule(
            "old",
            "is:hidden OR tag:old-auto-tag",
            vec![Action::AddScore { value: 25 }],
        ),
        rule("new", "is:read", vec![Action::Notify]),
    ])
    .unwrap();
    let effects = rules
        .evaluate(&sources, &Manual::default(), Trigger::Manual, 7777)
        .unwrap();
    assert_eq!(effects.matched, ["new"]);
    assert_eq!(effects.score, 5);
    assert!(effects.tags.is_empty() && !effects.hidden);
    assert!(effects.read && effects.starred && effects.read_later);
    assert!(effects.notify && effects.suppressed);
    assert_eq!(
        effects,
        rules
            .evaluate(&sources, &Manual::default(), Trigger::Manual, 7777)
            .unwrap()
    );
}

#[test]
fn tag_equality_and_last_action_wins_across_rules() {
    let rules = RuleSet::compile(&[
        rule(
            "a",
            "Tokyo",
            vec![
                Action::AddTag {
                    tag: "Release".into(),
                },
                Action::ReadLater,
                Action::Star,
                Action::MarkRead,
            ],
        ),
        rule(
            "b",
            "Tokyo",
            vec![
                Action::RemoveTag {
                    tag: "ｒｅｌｅａｓｅ".into(),
                },
                Action::RemoveReadLater,
                Action::Unstar,
                Action::MarkUnread,
            ],
        ),
    ])
    .unwrap();
    let fx = rules
        .evaluate(&docs(), &Manual::default(), Trigger::NewArticle, 0)
        .unwrap();
    assert!(!fx.read_later && !fx.starred && !fx.read && fx.tags.is_empty());
    assert_eq!(fx.reasons.len(), 2);
}

#[test]
fn explicit_trigger_subset_and_disabled_rules() {
    let mut disabled = rule("disabled", "is:unread", vec![Action::Star]);
    disabled.enabled = false;
    let mut enabled = rule("only_new_source", "is:unread", vec![Action::MarkRead]);
    enabled.on = vec![Trigger::NewSource];
    let rules = RuleSet::compile(&[disabled, enabled]).unwrap();
    for trigger in [
        Trigger::NewArticle,
        Trigger::ArticleUpdated,
        Trigger::Manual,
        Trigger::NewSource,
    ] {
        let fx = rules
            .evaluate(&docs(), &Manual::default(), trigger, 0)
            .unwrap();
        assert_eq!(fx.read, trigger == Trigger::NewSource);
        assert!(!fx.starred);
    }
}

#[test]
fn score_range_is_checked_after_all_contributions() {
    let first = rule("raise", "Tokyo", vec![Action::AddScore { value: i32::MAX }]);
    let last = rule("lower", "Tokyo", vec![Action::AddScore { value: -100 }]);
    let inputs = docs();
    let eval = |defs: &[Rule]| {
        RuleSet::compile(defs)
            .unwrap()
            .evaluate(&inputs, &Manual::default(), Trigger::Manual, 0)
    };
    assert_eq!(
        eval(std::slice::from_ref(&first)).unwrap_err(),
        RuleError::Overflow
    );
    assert_eq!(eval(&[first, last]).unwrap().score, i32::MAX - 95);
    assert_eq!(
        RuleSet::default()
            .evaluate(&[], &Manual::default(), Trigger::Manual, 0)
            .unwrap_err(),
        RuleError::NoSource
    );
}

#[test]
fn validated_named_actions_and_defaults() {
    let def: Rule = serde_json::from_value(json!({
        "id":"rust-release","name":"Rust releases","condition":"title:Rust title:Announcing",
        "actions":[{"type":"add_tag","tag":"release"},{"type":"add_score","value":100}]
    }))
    .unwrap();
    assert!(def.enabled && def.on.len() == 4);
    assert_eq!(
        serde_json::to_value(&def).unwrap()["actions"][1]["value"],
        100
    );
    assert!(RuleSet::compile(std::slice::from_ref(&def)).is_ok());
    assert!(RuleSet::compile(&[def.clone(), def]).is_err());
    assert!(
        serde_json::from_value::<Action>(json!({"type":"shell","command":"anything"})).is_err()
    );
    assert!(
        serde_json::from_value::<Action>(json!({"type":"add_tag","tag":"x","unknown":1})).is_err()
    );
    assert!(
        serde_json::to_value(schemars::schema_for!(Rule))
            .unwrap()
            .is_object()
    );
    for rule in [
        rule("", "is:unread", vec![Action::Hide]),
        rule("a", " ", vec![Action::Hide]),
        rule("a", "search:saved", vec![Action::Hide]),
        rule("a", "is:unread", vec![]),
        rule("a", "is:unread", vec![Action::AddTag { tag: " ".into() }]),
    ] {
        assert!(RuleSet::compile(&[rule]).is_err());
    }
}

proptest! {
    #[test]
    fn contributions_once_per_article_and_no_accumulation(
        base in -10000i32..10000,
        amount in -5000i32..5000,
        manual in any::<Option<bool>>(),
    ) {
        let definitions = [rule("score","is:unread",vec![Action::AddScore{value:amount},Action::Star])];
        let compiled = RuleSet::compile(&definitions).unwrap();
        let overrides=Manual {starred:manual,..Default::default()};
        let mut input=docs();
        input[0].score=base;
        input[1].score=base-1;
        let once=compiled.evaluate(&input,&overrides,Trigger::Manual,0).unwrap();
        input[0].starred=once.starred;
        let twice=compiled.evaluate(&input,&overrides,Trigger::Manual,1).unwrap();
        prop_assert_eq!(once.score,base+amount);
        prop_assert_eq!(once.starred,manual.unwrap_or(true));
        prop_assert_eq!(once,twice);
    }
}

#[test]
fn an_explicit_read_override_is_in_the_rule_snapshot_without_resetting_its_time() {
    let compiled = RuleSet::compile(&[
        rule("read-now", "is:read read:now", vec![Action::Star]),
        rule("earlier", "is:read read:<now", vec![Action::ReadLater]),
        rule("try-to-undo", "is:read", vec![Action::MarkUnread]),
        rule("still-unread", "is:unread", vec![Action::Hide]),
    ])
    .unwrap();
    let manual = Manual {
        read: Some(true),
        ..Default::default()
    };
    let clock = Clock::new(5_000, "UTC").unwrap();
    let mut sources = docs();
    let fresh = compiled
        .evaluate_at(&sources, &manual, Trigger::Manual, &clock)
        .unwrap();
    assert_eq!(fresh.matched, ["read-now", "try-to-undo"]);
    assert!(fresh.read && fresh.starred && !fresh.read_later && !fresh.hidden);
    sources[0].read_at = Some(1_000);
    let existing = compiled
        .evaluate_at(&sources, &manual, Trigger::Manual, &clock)
        .unwrap();
    assert_eq!(existing.matched, ["earlier", "try-to-undo"]);
    assert!(existing.read && !existing.starred && existing.read_later && !existing.hidden);
}
