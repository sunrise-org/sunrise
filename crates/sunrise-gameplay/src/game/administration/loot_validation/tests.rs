use super::*;
use serde_json::json;

fn catalog<'a>(predicates: &'a LootEntries, item_modifiers: &'a LootEntries) -> LootCatalog<'a> {
    LootCatalog {
        predicates,
        item_modifiers,
        predicate_tags: None,
        item_modifier_tags: None,
    }
}

#[test]
fn command_predicate_vs_command_modifier_contexts() {
    let predicates = BTreeMap::new();
    let modifiers = BTreeMap::new();
    let catalog = catalog(&predicates, &modifiers);

    // `match_tool` in `command_predicate` is warning-only (AlwaysFalseWarning), NOT an error.
    let match_tool = json!({"type": "minecraft:match_tool"});
    let pred_report = validate_predicate(
        &catalog,
        None,
        &match_tool,
        ContextKeySet::COMMAND_PREDICATE,
    );
    assert!(!pred_report.has_errors(), "{pred_report:?}");
    assert!(pred_report.has_warnings(), "{pred_report:?}");

    // Unguarded `copy_state` in `command_modifier` requires `block_state` -> ERROR.
    let copy_state = json!({
        "function": "minecraft:copy_state",
        "block": "minecraft:oak_log",
        "properties": ["axis"]
    });
    let mod_report =
        validate_item_modifier(&catalog, None, &copy_state, ContextKeySet::COMMAND_MODIFIER);
    assert!(mod_report.has_errors(), "{mod_report:?}");

    // Same `copy_state` in `block` context succeeds with no errors.
    let block_report = validate_item_modifier(&catalog, None, &copy_state, ContextKeySet::BLOCK);
    assert!(!block_report.has_errors(), "{block_report:?}");
}

#[test]
fn guarded_clause_skips_body_when_condition_always_false() {
    let predicates = BTreeMap::new();
    let modifiers = BTreeMap::new();
    let catalog = catalog(&predicates, &modifiers);

    // Guarded by `match_block` (always false in `command_modifier`) -> warning only, NO error!
    let guarded = json!({
        "function": "minecraft:copy_state",
        "block": "minecraft:oak_log",
        "properties": ["axis"],
        "condition": {"type": "minecraft:match_block"}
    });
    let report = validate_item_modifier(&catalog, None, &guarded, ContextKeySet::COMMAND_MODIFIER);
    assert!(
        !report.has_errors(),
        "guarded clause should not error: {report:?}"
    );
    assert!(
        report.has_warnings(),
        "guarded clause should emit AlwaysFalseWarning: {report:?}"
    );

    // Inverted guard (`!match_block` -> AlwaysTrue) DOES validate body -> ERROR!
    let inverted_guard = json!({
        "function": "minecraft:copy_state",
        "block": "minecraft:oak_log",
        "properties": ["axis"],
        "condition": {
            "type": "minecraft:inverted",
            "term": {"type": "minecraft:match_block"}
        }
    });
    let report = validate_item_modifier(
        &catalog,
        None,
        &inverted_guard,
        ContextKeySet::COMMAND_MODIFIER,
    );
    assert!(
        report.has_errors(),
        "inverted guard can pass so body must error: {report:?}"
    );
    assert!(
        report.has_warnings(),
        "inverted guard should emit AlwaysTrueWarning: {report:?}"
    );
}

#[test]
fn detects_recursive_id_and_tag_calls() {
    let mut predicates = BTreeMap::new();
    predicates.insert(
        "test:a".into(),
        json!({"type": "minecraft:reference", "name": "test:b"}),
    );
    predicates.insert(
        "test:b".into(),
        json!({"type": "minecraft:reference", "name": "test:a"}),
    );
    predicates.insert(
        "test:tag_loop".into(),
        json!({"type": "minecraft:all_of", "terms": "#test:loop"}),
    );
    let predicate_tags = RegistryTags::from([("test:loop".into(), vec!["test:tag_loop".into()])]);
    let modifiers = BTreeMap::new();
    let catalog = LootCatalog {
        predicate_tags: Some(&predicate_tags),
        ..catalog(&predicates, &modifiers)
    };

    let id_cycle = validate_predicate(
        &catalog,
        Some("test:a"),
        &predicates["test:a"],
        ContextKeySet::ALL_PARAMS,
    );
    assert!(id_cycle.has_errors());
    assert!(
        id_cycle
            .errors()
            .any(|e| e.message.contains("recursively called")),
        "{id_cycle:?}"
    );

    let tag_cycle = validate_predicate(
        &catalog,
        Some("test:tag_loop"),
        &predicates["test:tag_loop"],
        ContextKeySet::ALL_PARAMS,
    );
    assert!(tag_cycle.has_errors());
    assert!(
        tag_cycle
            .errors()
            .any(|e| e.message.contains("recursively called")),
        "{tag_cycle:?}"
    );
}

#[test]
fn pack_catalog_keeps_warning_only_entries_and_rejects_cyclic_ones() {
    let mut predicates = BTreeMap::new();
    predicates.insert(
        "test:always_true".into(),
        json!({"type": "minecraft:all_of", "terms": []}),
    );
    predicates.insert(
        "test:self_cycle".into(),
        json!({"type": "minecraft:reference", "name": "test:self_cycle"}),
    );
    let modifiers = BTreeMap::new();
    let catalog = catalog(&predicates, &modifiers);

    let summary = validate_pack_catalog(&catalog);
    assert!(!summary.invalid_predicates.contains_key("test:always_true"));
    assert!(summary.invalid_predicates.contains_key("test:self_cycle"));
    assert!(
        summary
            .warnings
            .iter()
            .any(|(id, _)| id == "test:always_true")
    );
}

#[test]
fn a_condition_is_constant_only_where_vanilla_knows_its_answer() {
    let (predicates, modifiers) = (BTreeMap::new(), BTreeMap::new());
    let catalog = catalog(&predicates, &modifiers);
    let warnings = |condition: Value| -> Vec<String> {
        let report =
            validate_predicate(&catalog, None, &condition, ContextKeySet::COMMAND_PREDICATE);
        assert!(!report.has_errors(), "{report:?}");
        report.warnings().map(|w| w.message.clone()).collect()
    };
    let always = |answer: &str| {
        vec![format!(
            "Condition is always {answer} in context minecraft:command_predicate"
        )]
    };
    assert_eq!(
        warnings(json!({"type": "survives_explosion"})),
        always("true")
    );
    assert_eq!(warnings(json!({"type": "match_tool"})), always("false"));
    for unknown in [
        json!({"type": "table_bonus", "enchantment": "fortune", "chances": [0.5]}),
        json!({"type": "random_chance_with_enchanted_bonus", "unenchanted_chance": 0.1,
            "enchanted_chance": 0.2, "enchantment": "looting"}),
    ] {
        assert!(warnings(unknown.clone()).is_empty(), "{unknown}");
    }
}

#[test]
fn a_tags_terms_answer_from_its_bound_members() {
    let predicates = BTreeMap::from([
        ("test:never".to_owned(), json!({"type": "match_tool"})),
        ("test:chance".to_owned(), json!({"type": "random_chance"})),
    ]);
    let modifiers = BTreeMap::new();
    let tags = RegistryTags::from([
        ("test:never".into(), vec!["test:never".into()]),
        ("test:chance".into(), vec!["test:chance".into()]),
        ("test:empty".into(), Vec::new()),
        ("test:nested".into(), vec!["#test:never".into()]),
    ]);
    let bound = LootCatalog {
        predicate_tags: Some(&tags),
        ..catalog(&predicates, &modifiers)
    };
    let warns = |catalog: &LootCatalog<'_>, kind: &str, tag: &str| {
        let condition = json!({"type": kind, "terms": tag});
        validate_predicate(catalog, None, &condition, ContextKeySet::COMMAND_PREDICATE)
            .has_warnings()
    };
    for kind in ["all_of", "any_of"] {
        assert!(warns(&bound, kind, "#test:never"), "{kind}");
        assert!(warns(&bound, kind, "#test:empty"), "{kind}");
        assert!(warns(&bound, kind, "#test:nested"), "{kind}");
        assert!(!warns(&bound, kind, "#test:chance"), "{kind}");
        assert!(!warns(
            &catalog(&predicates, &modifiers),
            kind,
            "#test:never"
        ));
    }
}

#[test]
fn a_modifier_needs_only_the_parameters_vanilla_names() {
    let (predicates, modifiers) = (BTreeMap::new(), BTreeMap::new());
    let catalog = catalog(&predicates, &modifiers);
    let refused = |modifier: Value| {
        validate_item_modifier(&catalog, None, &modifier, ContextKeySet::COMMAND_MODIFIER)
            .has_errors()
    };
    for accepted in [
        json!({"function": "explosion_decay"}),
        json!({"function": "set_name", "name": "a", "target": "item_name"}),
        json!({"function": "set_name", "name": "a", "target": "item_name", "entity": "this"}),
        json!({"function": "fill_player_head", "entity": "this"}),
        json!({"function": "enchant_randomly"}),
    ] {
        assert!(!refused(accepted.clone()), "{accepted}");
    }
    for missing in [
        json!({"function": "set_name", "name": "a", "target": "item_name", "entity": "attacker"}),
        json!({"function": "fill_player_head", "entity": "attacker"}),
        json!({"function": "enchant_randomly", "include_additional_cost_component": true}),
        json!({"function": "copy_components", "source": "tool"}),
    ] {
        assert!(refused(missing.clone()), "{missing}");
    }
}

#[test]
fn a_loaded_predicate_is_walked_once_until_the_store_is_replaced() {
    let loops = json!({"type": "all_of", "terms": ["test:named"]});
    let valid = json!({"type": "random_chance", "chance": 0.5});
    let predicates = BTreeMap::from([("test:named".to_owned(), loops.clone())]);
    let modifiers = BTreeMap::new();
    let catalog = catalog(&predicates, &modifiers);
    let mut validation = CommandValidation::default();
    assert!(!validation.predicate(&catalog, Some("test:named"), &loops));
    assert!(validation.predicate(&catalog, Some("test:named"), &valid));
    // Already validated: the refused value is not walked again.
    assert!(validation.predicate(&catalog, Some("test:named"), &loops));
    assert!(!CommandValidation::default().predicate(&catalog, Some("test:named"), &loops));
}
