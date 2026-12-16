//! Focused SPEC section 4-7 cases that the shared conformance fixtures do not pin down.
//!
//! These cover the rules with no fixture coverage: the separator dot of `prefix.*` wildcards,
//! regex anchoring and fail-closed compilation, shorthand range/list/pipe expansion, inclusive
//! expiry boundaries, cycle safety, tie-breaking, and nil-entity source labels.

use std::collections::BTreeMap;

use stonyperms_core::local::engine::{
    EngineConfig, LocalEngine, StackConfig, evaluate_node_match, select_best_node,
};
use stonyperms_core::local::model::{Affix, Group, Inheritance, MetaEntry, Node, User};
use stonyperms_core::local::storage::DataBundle;
use stonyperms_core::model::Tri;
use uuid::Uuid;

fn ctx(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn node(key: &str, value: bool) -> Node {
    Node {
        key: key.to_owned(),
        value,
        ..Node::default()
    }
}

fn group(name: &str, weight: i32) -> Group {
    Group::new(name, weight)
}

fn engine(groups: Vec<Group>, users: Vec<User>) -> LocalEngine {
    LocalEngine::new(
        DataBundle {
            groups: groups
                .into_iter()
                .map(|group| (group.name.clone(), group))
                .collect(),
            users: users.into_iter().map(|user| (user.uuid, user)).collect(),
            ..DataBundle::default()
        },
        EngineConfig::default(),
    )
}

#[test]
fn prefix_wildcards_keep_the_separator_dot() {
    // SPEC 4.2: prefix = key without the trailing `*`, so the dot stays part of the prefix.
    let miss = evaluate_node_match("a.*", "anything");
    assert!(!miss.matched, "`a.*` must not match `anything`");
    assert!(
        !evaluate_node_match("a.*", "a").matched,
        "`a.*` must not match `a`"
    );

    let hit = evaluate_node_match("a.*", "a.b");
    assert!(hit.matched && !hit.exact);
    assert_eq!(hit.specificity, 2, "specificity is the prefix length");

    assert_eq!(
        evaluate_node_match("essentials.*", "essentials.god").specificity,
        11
    );

    let universal = evaluate_node_match("*", "anything");
    assert!(universal.matched && !universal.exact);
    assert_eq!(universal.specificity, 1);
    assert!(
        !evaluate_node_match("*", "").matched,
        "empty permissions never match"
    );
}

#[test]
fn exact_nodes_beat_wildcards_and_longer_wildcards_win() {
    let empty = BTreeMap::new();
    let nodes = [
        node("essentials.*", true),
        node("essentials.god", false),
        node("a.b.*", false),
    ];
    let (best, exact) = select_best_node(&nodes, "essentials.god", &empty, 0).unwrap();
    assert!(exact, "the literal key wins over the wildcard");
    assert!(!best.value);

    let (wildcard, exact) = select_best_node(&nodes, "a.b.c", &empty, 0).unwrap();
    assert!(!exact);
    assert_eq!(wildcard.key, "a.b.*");
    assert_eq!(wildcard.contexts.len(), 0);

    let deny_tie = [node("x.*", true), node("x.*", false)];
    let (denied, _) = select_best_node(&deny_tie, "x.y", &empty, 0).unwrap();
    assert!(!denied.value, "a denial wins a complete tie");

    let longer_wins = [node("p.*", true), node("p.q.*", false)];
    let (best, _) = select_best_node(&longer_wins, "p.q.r", &empty, 0).unwrap();
    assert_eq!(best.key, "p.q.*");
}

#[test]
fn regex_nodes_are_anchored_case_insensitive_and_fail_closed() {
    let matched = evaluate_node_match("r=kit\\.(starter|vip)", "kit.vip");
    assert!(matched.matched && !matched.exact);
    assert_eq!(matched.specificity, "kit\\.(starter|vip)".len());
    assert!(
        !evaluate_node_match("r=kit\\.(starter|vip)", "xkit.vip").matched,
        "patterns are anchored with ^(?:...)$"
    );
    assert!(
        evaluate_node_match("R=ABC", "abc").matched,
        "`r=` is case-insensitive"
    );
    assert!(
        !evaluate_node_match("r=(", "anything").matched,
        "invalid patterns fail closed"
    );
    assert!(!evaluate_node_match("r=", "anything").matched);

    let pathological = "a".repeat(25) + "c";
    assert!(!evaluate_node_match("r=(a+)+b", &pathological).matched);
}

#[test]
fn shorthand_expansions_cover_ranges_lists_and_pipes() {
    let ranges = evaluate_node_match("homes.{1-5}", "homes.3");
    assert!(
        ranges.matched && ranges.exact,
        "expanded candidates match exactly"
    );
    assert_eq!(ranges.specificity, "homes.3".len());
    assert!(!evaluate_node_match("homes.{1-5}", "homes.6").matched);
    assert!(
        evaluate_node_match("range.{3-1}", "range.2").matched,
        "descending ranges expand too"
    );

    let pipes = evaluate_node_match("perk.(a|b).use", "perk.b.use");
    assert!(pipes.matched && pipes.exact);

    let wildcard = evaluate_node_match("cosmetic.{fly,glow}.*", "cosmetic.glow.blue");
    assert!(wildcard.matched && !wildcard.exact);
    assert_eq!(wildcard.specificity, "cosmetic.glow.".len());

    let star = evaluate_node_match("{*,x}", "anything");
    assert!(star.matched && !star.exact);
    assert_eq!(star.specificity, 1);
}

#[test]
fn inheritance_is_cycle_safe_and_weight_ordered() {
    let mut cyc_a = group("cyc_a", 20);
    cyc_a.parents = vec![Inheritance {
        group: "cyc_b".to_owned(),
        ..Inheritance::default()
    }];
    let mut cyc_b = group("cyc_b", 20);
    cyc_b.parents = vec![Inheritance {
        group: "cyc_a".to_owned(),
        ..Inheritance::default()
    }];
    let mut scoped = group("scoped", 90);
    scoped.parents = vec![Inheritance {
        group: "cyc_a".to_owned(),
        contexts: ctx(&[("server", "cycle")]),
        ..Inheritance::default()
    }];
    let default = group("default", 0);
    let engine = engine(vec![cyc_a, cyc_b, scoped, default], Vec::new());

    let mut user = User::new(Uuid::nil(), "Stacker");
    user.primary_group = "cyc_a".to_owned();
    user.parents = vec![Inheritance {
        group: "scoped".to_owned(),
        contexts: ctx(&[("server", "cycle")]),
        ..Inheritance::default()
    }];

    let names: Vec<String> = engine
        .resolve_inherited_groups(&user, &ctx(&[]), 0)
        .iter()
        .map(|group| group.name.clone())
        .collect();
    assert_eq!(
        names,
        ["cyc_a", "cyc_b"],
        "cycles terminate, weight desc, name asc"
    );

    let scoped_names: Vec<String> = engine
        .resolve_inherited_groups(&user, &ctx(&[("server", "CYCLE")]), 0)
        .iter()
        .map(|group| group.name.clone())
        .collect();
    assert_eq!(
        scoped_names,
        ["scoped", "cyc_a", "cyc_b"],
        "context values compare case-insensitively"
    );

    user.primary_group.clear();
    let fallback: Vec<String> = engine
        .resolve_inherited_groups(&user, &ctx(&[]), 0)
        .iter()
        .map(|group| group.name.clone())
        .collect();
    assert_eq!(
        fallback,
        ["default"],
        "an empty primaryGroup falls back to default; the scoped parent is inactive"
    );

    let scoped_fallback: Vec<String> = engine
        .resolve_inherited_groups(&user, &ctx(&[("server", "cycle")]), 0)
        .iter()
        .map(|group| group.name.clone())
        .collect();
    assert_eq!(
        scoped_fallback,
        ["scoped", "cyc_a", "cyc_b", "default"],
        "the scoped parent joins the default fallback, ordered by weight"
    );
}

#[test]
fn evaluation_reports_gate_source_labels() {
    let mut vip = group("vip", 50);
    vip.nodes = vec![node("kit.*", true)];
    let mut default = group("default", 0);
    default.nodes = vec![node("kit.*", true)];
    let uuid = Uuid::from_u128(7);
    let mut user = User::new(uuid, "Labeler");
    user.primary_group = "vip".to_owned();
    let engine = engine(vec![vip, default], vec![user.clone()]);

    let wildcard = engine.evaluate(&user, "kit.diamond", &ctx(&[]));
    assert_eq!(wildcard.value, Tri::True);
    assert_eq!(wildcard.source, "group:vip:wildcard (kit.*)");

    let user_side = engine.evaluate(&user, "unmatched", &ctx(&[]));
    assert_eq!(user_side.value, Tri::Undefined);
    assert_eq!(user_side.source, "default (undefined)");

    let nil_user = engine.evaluate_at(None, "*", &ctx(&[]), 0);
    assert_eq!(nil_user.value, Tri::Undefined);
    assert_eq!(nil_user.source, "none (nil user)");

    let nil_group = engine.group_permission_value_at(None, "*", &ctx(&[]), 0);
    assert_eq!(nil_group.source, "none (nil group)");

    let unknown = engine.check_at(Uuid::from_u128(99), "kit.diamond", &ctx(&[]), 0);
    assert_eq!(unknown.value, Tri::True, "synthetic users inherit default");
    assert_eq!(unknown.source, "group:default:wildcard (kit.*)");
}

#[test]
fn expiry_boundary_is_inclusive_and_contexts_gate_nodes() {
    let mut vip = group("vip", 50);
    vip.nodes = vec![
        Node {
            key: "temp.perm".to_owned(),
            value: true,
            expiry: 100,
            ..Node::default()
        },
        Node {
            key: "scoped.perm".to_owned(),
            value: true,
            contexts: ctx(&[("world", "SPAWN")]),
            ..Node::default()
        },
    ];
    let mut user = User::new(Uuid::from_u128(1), "Boundary");
    user.primary_group = "vip".to_owned();
    let engine = engine(vec![vip], vec![user.clone()]);

    assert_eq!(
        engine
            .evaluate_at(Some(&user), "temp.perm", &ctx(&[]), 99)
            .value,
        Tri::True
    );
    assert_eq!(
        engine
            .evaluate_at(Some(&user), "temp.perm", &ctx(&[]), 100)
            .value,
        Tri::Undefined,
        "now == expiry is expired"
    );
    assert_eq!(
        engine
            .evaluate_at(Some(&user), "scoped.perm", &ctx(&[("world", "spawn")]), 0)
            .value,
        Tri::True
    );
    assert_eq!(
        engine
            .evaluate_at(Some(&user), "scoped.perm", &ctx(&[]), 0)
            .value,
        Tri::Undefined
    );
}

#[test]
fn metadata_prefers_specific_context_then_priority() {
    let mut vip = group("vip", 50);
    vip.meta.insert("homes".to_owned(), "5".to_owned());
    vip.meta_entries = vec![
        MetaEntry {
            key: "color".to_owned(),
            value: "aqua".to_owned(),
            priority: 5,
            ..MetaEntry::default()
        },
        MetaEntry {
            key: "color".to_owned(),
            value: "gold".to_owned(),
            priority: 10,
            ..MetaEntry::default()
        },
        MetaEntry {
            key: "color".to_owned(),
            value: "dark_purple".to_owned(),
            priority: 1,
            contexts: ctx(&[("server", "creative")]),
            ..MetaEntry::default()
        },
    ];
    let mut user = User::new(Uuid::from_u128(2), "Meta");
    user.primary_group = "vip".to_owned();
    user.meta.insert("Shared".to_owned(), "user".to_owned());
    user.meta_entries = vec![MetaEntry {
        key: "nickname".to_owned(),
        value: "Ally".to_owned(),
        priority: 10,
        ..MetaEntry::default()
    }];
    let engine = engine(vec![vip], vec![user.clone()]);

    let meta = engine.resolve_all_meta_at(Some(&user), &ctx(&[]), 0);
    assert_eq!(meta.get("color").map(String::as_str), Some("gold"));
    assert_eq!(meta.get("homes").map(String::as_str), Some("5"));
    assert_eq!(meta.get("Shared").map(String::as_str), Some("user"));

    let creative = engine.resolve_all_meta_at(Some(&user), &ctx(&[("server", "creative")]), 0);
    assert_eq!(
        creative.get("color").map(String::as_str),
        Some("dark_purple"),
        "more contexts beat higher priority"
    );

    assert_eq!(
        engine.meta_with_context_at(Some(&user), "shared", &ctx(&[]), 0),
        Some("user".to_owned()),
        "lookup falls back to a case-insensitive match"
    );
    assert_eq!(
        engine.meta_with_context_at(Some(&user), "missing", &ctx(&[]), 0),
        None
    );
}

#[test]
fn stacked_affixes_sort_dedupe_and_apply_spacers() {
    let mut vip = group("vip", 50);
    vip.prefixes = vec![Affix {
        priority: 50,
        value: "&a[VIP] ".to_owned(),
        ..Affix::default()
    }];
    let mut default = group("default", 0);
    default.prefixes = vec![Affix {
        priority: 10,
        value: "&7[Member] ".to_owned(),
        ..Affix::default()
    }];
    default.suffixes = vec![Affix {
        priority: 10,
        value: " &7[M]".to_owned(),
        ..Affix::default()
    }];

    let mut user = User::new(Uuid::from_u128(3), "Stacked");
    user.primary_group = "vip".to_owned();
    user.parents = vec![
        Inheritance {
            group: "vip".to_owned(),
            ..Inheritance::default()
        },
        Inheritance {
            group: "default".to_owned(),
            ..Inheritance::default()
        },
    ];
    user.prefixes = vec![
        Affix {
            priority: 200,
            value: "&a[VIP] ".to_owned(),
            ..Affix::default()
        },
        Affix {
            priority: 300,
            value: "&b[User]".to_owned(),
            ..Affix::default()
        },
    ];

    let mut engine = engine(vec![vip, default], vec![user.clone()]);
    engine.set_stack(StackConfig {
        prefix_enabled: true,
        prefix_start_spacer: "[".to_owned(),
        prefix_mid_spacer: "|".to_owned(),
        prefix_end_spacer: "]".to_owned(),
        suffix_enabled: true,
        suffix_mid_spacer: " ".to_owned(),
        deduplicate: true,
        ..StackConfig::default()
    });

    assert_eq!(
        engine.prefix_at(Some(&user), &ctx(&[]), 0),
        "[&b[User]|&a[VIP] |&7[Member] ]"
    );
    assert_eq!(engine.suffix_at(Some(&user), &ctx(&[]), 0), " &7[M]");

    engine.set_stack(StackConfig::default());
    assert_eq!(
        engine.prefix_at(Some(&user), &ctx(&[]), 0),
        "&b[User]",
        "without stacking the highest user affix wins"
    );
}
