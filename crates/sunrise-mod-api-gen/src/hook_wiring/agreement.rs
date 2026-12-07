//! Bidirectional agreement check between the hook/host catalog + routes and the actual
//! generated declarations and forwarders (run inside `sunrise-hook-wiring` / `verify-static`,
//! without any checked-in generated snapshot; #3711 Q1).
use crate::{
    Catalog,
    dispatch::{is_render, part_trait_and_table},
    gameplay::{Borrow, GameplayAudit, GameplayPackage, RouteKind, Routing},
    hook_id,
    host::HostCallee,
};
use quote::ToTokens;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use syn::{FnArg, ImplItem, Item, TraitItem};

const HOOK_TRAITS: &[(&str, &[&str])] = &[
    ("Hooks", &["subscribed", "listeners", "register"]),
    (
        "BlockPart",
        &["block_subscribed", "explosion_resistance_is_pure"],
    ),
    ("BlockEntityPart", &["block_entity_subscribed"]),
    ("ItemPart", &["item_subscribed"]),
    ("MenuPart", &["menu_subscribed"]),
    ("MobEffectPart", &["effect_subscribed"]),
    ("FluidPart", &["fluid_subscribed"]),
    ("EntityPart", &["entity_subscribed"]),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct GeneratedForwarder {
    borrow: Borrow,
    arity: usize,
    calls: BTreeSet<String>,
}

/// Verify bidirectional agreement between:
/// 1. `catalog.hooks` and the generated `Hooks` / `*Part` traits + `HookId` enum in
///    `mod_api_generated.rs`,
/// 2. host areas + `routing` and the generated forwarders in `game_host_generated.rs` for every
///    gameplay package.
pub(super) fn check(root: &Path, routing: &Routing, catalog: &Catalog) -> Result<(), String> {
    let hooks_code = crate::hooks_source(catalog)?;
    verify_hooks_agreement(catalog, &hooks_code)?;

    let areas = crate::host::load(root)?;
    for package in GameplayPackage::ALL {
        let expected_labels = crate::host::host_method_labels(&areas, package, routing)
            .map_err(|e| format!("{}: {e}", package.domain().key))?;
        let expected = crate::host::host_callees(&areas, package, routing)
            .map_err(|e| format!("{}: {e}", package.domain().key))?;
        let mut audit = GameplayAudit::default();
        let host_body = crate::host::gameplay_forwarders(&areas, package, routing, &mut audit)
            .map_err(|e| format!("{}: {e}", package.domain().key))?;
        if let Some(issue) = audit.issues.first() {
            return Err(format!(
                "{}: {}: {}",
                package.domain().key,
                issue.entry,
                issue.reason
            ));
        }
        let generated_source = format!("mod generated {{\n{host_body}\n}}\n");
        verify_host_forwarders_agreement(package, &expected_labels, &expected, &generated_source)?;
    }
    Ok(())
}

fn verify_hooks_agreement(catalog: &Catalog, generated_hooks_code: &str) -> Result<(), String> {
    let file = syn::parse_file(generated_hooks_code)
        .map_err(|e| format!("generated mod_api_generated.rs parse error: {e}"))?;

    let mut hook_id_variants = BTreeSet::new();
    let mut trait_methods = BTreeMap::<&'static str, BTreeSet<String>>::new();

    for item in &file.items {
        match item {
            Item::Enum(en) if en.ident == "HookId" => {
                for variant in &en.variants {
                    let name = variant.ident.to_string();
                    if !hook_id_variants.insert(name.clone()) {
                        return Err(format!("HookId: duplicate generated variant {name}"));
                    }
                }
            }
            Item::Trait(tr) => {
                let Some(&(trait_name, builtins)) =
                    HOOK_TRAITS.iter().find(|(name, _)| tr.ident == *name)
                else {
                    continue;
                };
                let methods = trait_methods.entry(trait_name).or_default();
                for member in &tr.items {
                    if let TraitItem::Fn(method) = member {
                        let name = method.sig.ident.to_string();
                        if builtins.contains(&name.as_str()) {
                            continue;
                        }
                        if !methods.insert(name.clone()) {
                            return Err(format!("{trait_name}: duplicate generated method {name}"));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut seen_hooks = BTreeSet::new();
    let mut expected_variants = BTreeSet::new();
    let mut expected_trait_methods = BTreeMap::<&'static str, BTreeSet<String>>::new();
    for hook in &catalog.hooks {
        if is_render(hook) {
            continue;
        }
        if !seen_hooks.insert(hook.name.as_str()) {
            return Err(format!("catalog: duplicate hook {}", hook.name));
        }
        let pascal = hook_id(&hook.name);
        expected_variants.insert(pascal.clone());
        if !hook_id_variants.contains(&pascal) {
            return Err(format!(
                "catalog/generated drift: hook {} missing HookId::{pascal}",
                hook.name
            ));
        }

        let mut require_trait_method = |trait_name: &'static str| -> Result<(), String> {
            expected_trait_methods
                .entry(trait_name)
                .or_default()
                .insert(hook.name.clone());
            if !trait_methods
                .get(trait_name)
                .is_some_and(|methods| methods.contains(&hook.name))
            {
                return Err(format!(
                    "catalog/generated drift: hook {} missing {trait_name}::{}",
                    hook.name, hook.name
                ));
            }
            Ok(())
        };

        match &hook.scope {
            Some(scope) => {
                let (part_trait, _) = part_trait_and_table(scope.kind);
                require_trait_method(part_trait)?;
            }
            None => {
                require_trait_method("Hooks")?;
                if let Some(part_kind) = hook.part {
                    let (part_trait, _) = part_trait_and_table(part_kind);
                    require_trait_method(part_trait)?;
                }
            }
        }
    }

    if let Some(extra_variant) = hook_id_variants.difference(&expected_variants).next() {
        return Err(format!(
            "catalog/generated drift: extra generated HookId::{extra_variant} not in catalog"
        ));
    }
    let empty = BTreeSet::new();
    for (trait_name, methods) in &trait_methods {
        let expected = expected_trait_methods.get(trait_name).unwrap_or(&empty);
        if let Some(extra_method) = methods.difference(expected).next() {
            return Err(format!(
                "catalog/generated drift: extra generated {trait_name}::{extra_method} not in catalog"
            ));
        }
    }
    Ok(())
}

fn verify_host_forwarders_agreement(
    package: GameplayPackage,
    expected_labels: &BTreeSet<String>,
    expected_callees: &[HostCallee],
    generated_source: &str,
) -> Result<(), String> {
    let library = package.domain().key;
    let file = syn::parse_file(generated_source)
        .map_err(|e| format!("{library}: generated host forwarders parse error: {e}"))?;

    let mut actual = BTreeMap::<String, GeneratedForwarder>::new();
    collect_forwarders(&file.items, &mut actual, library)?;

    if let Some(missing) = expected_labels
        .iter()
        .find(|label| !actual.contains_key(*label))
    {
        return Err(format!(
            "{library}: catalog/route drift: missing generated forwarder {missing}"
        ));
    }
    if let Some(extra) = actual
        .keys()
        .find(|label| !expected_labels.contains(*label))
    {
        return Err(format!(
            "{library}: catalog/route drift: extra generated forwarder {extra} not in routes"
        ));
    }

    let mut expected_by_label = BTreeMap::<&str, Vec<&HostCallee>>::new();
    for callee in expected_callees {
        expected_by_label
            .entry(callee.label.as_str())
            .or_default()
            .push(callee);
    }

    for (label, callees) in expected_by_label {
        if label == "items" {
            for exp in callees {
                let expected_callee = expected_callee_path(package, exp);
                let expected_norm = normalize_tokens(&expected_callee);
                if !actual
                    .values()
                    .any(|generated| generated.calls.contains(&expected_norm))
                {
                    return Err(format!(
                        "{library}: items: missing generated conversion receiver call {expected_callee}"
                    ));
                }
            }
            continue;
        }

        let Some(generated) = actual.get(label) else {
            return Err(format!(
                "{library}: catalog/route drift: missing generated forwarder {label}"
            ));
        };
        for exp in &callees {
            let is_common_items = callees.len() > 1
                && package == GameplayPackage::Common
                && exp.method == "items"
                && exp.arity == 0;
            let is_table_of =
                callees.len() > 1 && exp.method == "of" && exp.kind == RouteKind::Static;
            if !is_common_items && !is_table_of {
                if generated.arity != exp.arity {
                    return Err(format!(
                        "{library}: {label}: arity mismatch (expected {}, generated {})",
                        exp.arity, generated.arity
                    ));
                }
                if exp.borrow != Borrow::None && generated.borrow != exp.borrow {
                    return Err(format!(
                        "{library}: {label}: receiver mismatch (expected {:?}, generated {:?})",
                        exp.borrow, generated.borrow
                    ));
                }
            }
            let expected_callee = expected_callee_path(package, exp);
            let expected_norm = normalize_tokens(&expected_callee);
            let matched = generated.calls.contains(&expected_norm)
                || (is_common_items && generated.calls.contains("Self::items"));
            if !matched {
                return Err(format!(
                    "{library}: {label}: misrouted forwarder (expected {expected_callee}, generated {:?})",
                    generated.calls
                ));
            }
        }
    }

    Ok(())
}

fn expected_callee_path(package: GameplayPackage, callee: &HostCallee) -> String {
    let trait_route = matches!(
        callee.kind,
        RouteKind::SharedTrait | RouteKind::SideOperation
    );
    if trait_route {
        format!(
            "<crate::game::{}<'_> as {}>::{}",
            package.game_type(),
            callee.owner,
            callee.method
        )
    } else if syn::parse_str::<syn::TypePath>(&callee.owner).is_ok_and(|ty| {
        ty.path
            .segments
            .last()
            .is_some_and(|segment| !segment.arguments.is_empty())
    }) {
        format!("<{}>::{}", callee.owner, callee.method)
    } else {
        format!("{}::{}", callee.owner, callee.method)
    }
}

fn collect_forwarders(
    items: &[Item],
    out: &mut BTreeMap<String, GeneratedForwarder>,
    library: &str,
) -> Result<(), String> {
    for item in items {
        match item {
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    collect_forwarders(inner, out, library)?;
                }
            }
            Item::Impl(imp) => {
                let Some((_, trait_path, _)) = &imp.trait_ else {
                    continue;
                };
                let trait_name = trait_path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                for member in &imp.items {
                    let ImplItem::Fn(method) = member else {
                        continue;
                    };
                    let name = method.sig.ident.to_string();
                    let label = format!("{trait_name}::{name}");
                    let borrow = match method.sig.receiver() {
                        None => Borrow::None,
                        Some(r) if r.reference.is_some() && r.mutability.is_some() => {
                            Borrow::Mutable
                        }
                        Some(r) if r.reference.is_some() => Borrow::Shared,
                        Some(_) => Borrow::None,
                    };
                    let arity = method
                        .sig
                        .inputs
                        .iter()
                        .filter(|arg| matches!(arg, FnArg::Typed(_)))
                        .count();
                    let calls = collect_calls(&method.block.stmts);
                    if out
                        .insert(
                            label.clone(),
                            GeneratedForwarder {
                                borrow,
                                arity,
                                calls,
                            },
                        )
                        .is_some()
                    {
                        return Err(format!("{library}: duplicate generated forwarder {label}"));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_calls(stmts: &[syn::Stmt]) -> BTreeSet<String> {
    struct CallCollector(BTreeSet<String>);
    impl<'ast> syn::visit::Visit<'ast> for CallCollector {
        fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
            let call = normalize_tokens(&node.func.to_token_stream().to_string());
            if !is_wrapper_helper(&call) {
                self.0.insert(call);
            }
            syn::visit::visit_expr_call(self, node);
        }
    }
    let mut collector = CallCollector(BTreeSet::new());
    for stmt in stmts {
        syn::visit::Visit::visit_stmt(&mut collector, stmt);
    }
    collector.0
}

fn is_wrapper_helper(call: &str) -> bool {
    matches!(
        call,
        "mod_api::__private::game::CallbackOwner::call_host"
            | "call_write"
            | "call_stack_write"
            | "call_state_write"
            | "Ok"
            | "Err"
            | "Some"
            | "sunrise_sim::api_text::to_serialized_engine"
            | "sunrise_client_lib::api_text::to_serialized_engine"
    )
}

fn normalize_tokens(text: &str) -> String {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    compact.replace(",>", ">").replace(",)", ")")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Hook, PartKind, PartScope, Side};

    fn sample_callees() -> (BTreeSet<String>, Vec<HostCallee>) {
        let labels = ["AlphaHost::alpha", "BetaHost::beta"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let callees = vec![
            HostCallee {
                label: "AlphaHost::alpha".into(),
                owner: "::sunrise_gameplay_common::game::alpha::AlphaExt<'_>".into(),
                method: "alpha".into(),
                kind: RouteKind::SharedTrait,
                borrow: Borrow::Shared,
                arity: 1,
            },
            HostCallee {
                label: "BetaHost::beta".into(),
                owner: "::sunrise_gameplay_common::game::beta::BetaExt<'_>".into(),
                method: "beta".into(),
                kind: RouteKind::SharedTrait,
                borrow: Borrow::Shared,
                arity: 1,
            },
        ];
        (labels, callees)
    }

    #[test]
    fn agreement_check_catches_swapped_routes_even_with_equal_counts() {
        let (labels, expected) = sample_callees();
        // Counts are identical (2 expected, 2 generated), but AlphaHost::alpha and BetaHost::beta
        // have their routed owners swapped!
        let swapped_generated = r#"
mod generated {
    impl mod_api::AlphaHost for crate::game::ServerGame<'_> {
        fn alpha(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                <crate::game::ServerGame<'_> as ::sunrise_gameplay_common::game::beta::BetaExt<'_>>::alpha(self, x)
            })
        }
    }
    impl mod_api::BetaHost for crate::game::ServerGame<'_> {
        fn beta(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                <crate::game::ServerGame<'_> as ::sunrise_gameplay_common::game::alpha::AlphaExt<'_>>::beta(self, x)
            })
        }
    }
}
"#;
        let err = verify_host_forwarders_agreement(
            GameplayPackage::Server,
            &labels,
            &expected,
            swapped_generated,
        )
        .unwrap_err();
        assert!(
            err.contains("AlphaHost::alpha")
                && err.contains("misrouted")
                && !err.contains("CallbackOwner::call_host"),
            "expected misrouted AlphaHost::alpha without wrapper helper, got: {err}"
        );
    }

    #[test]
    fn agreement_check_accepts_wrapped_and_prettyprinted_forwarders_and_refuses_swapped() {
        let (labels, expected) = sample_callees();
        // Mirrors prettyplease::unparse output: CallbackOwner::call_host + call_write wrappers
        // and trailing commas inside line-wrapped angle-bracketed lifetimes (<'_,>).
        let wrapped_pretty = r#"
mod generated {
    impl mod_api::AlphaHost for crate::game::ServerGame<'_> {
        fn alpha(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                call_write(|| {
                    <crate::game::ServerGame<
                        '_,
                    > as ::sunrise_gameplay_common::game::alpha::AlphaExt<
                        '_,
                    >>::alpha(self, x)
                })
            })
        }
    }
    impl mod_api::BetaHost for crate::game::ServerGame<'_> {
        fn beta(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                <crate::game::ServerGame<
                    '_,
                > as ::sunrise_gameplay_common::game::beta::BetaExt<
                    '_,
                >>::beta(self, x)
            })
        }
    }
}
"#;
        verify_host_forwarders_agreement(
            GameplayPackage::Server,
            &labels,
            &expected,
            wrapped_pretty,
        )
        .unwrap();

        let wrapped_swapped = wrapped_pretty.replace("alpha::AlphaExt", "beta::BetaExt");
        let err = verify_host_forwarders_agreement(
            GameplayPackage::Server,
            &labels,
            &expected,
            &wrapped_swapped,
        )
        .unwrap_err();
        assert!(
            err.contains("AlphaHost::alpha")
                && err.contains("misrouted")
                && !err.contains("CallbackOwner::call_host")
                && !err.contains("call_write"),
            "expected misrouted AlphaHost::alpha without wrapper helpers, got: {err}"
        );
    }

    #[test]
    fn agreement_check_passes_when_routes_match_and_fails_on_missing_or_extra() {
        let (labels, expected) = sample_callees();
        let matching = r#"
mod generated {
    impl mod_api::AlphaHost for crate::game::ServerGame<'_> {
        fn alpha(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                <crate::game::ServerGame<'_> as ::sunrise_gameplay_common::game::alpha::AlphaExt<'_>>::alpha(self, x)
            })
        }
    }
    impl mod_api::BetaHost for crate::game::ServerGame<'_> {
        fn beta(&self, x: i32) {
            mod_api::__private::game::CallbackOwner::call_host(move || {
                <crate::game::ServerGame<'_> as ::sunrise_gameplay_common::game::beta::BetaExt<'_>>::beta(self, x)
            })
        }
    }
}
"#;
        verify_host_forwarders_agreement(GameplayPackage::Server, &labels, &expected, matching)
            .unwrap();

        let missing = r#"
mod generated {
    impl mod_api::AlphaHost for crate::game::ServerGame<'_> {
        fn alpha(&self, x: i32) {
            <crate::game::ServerGame<'_> as ::sunrise_gameplay_common::game::alpha::AlphaExt<'_>>::alpha(self, x)
        }
    }
}
"#;
        let err =
            verify_host_forwarders_agreement(GameplayPackage::Server, &labels, &expected, missing)
                .unwrap_err();
        assert!(
            err.contains("BetaHost::beta") && err.contains("missing"),
            "got: {err}"
        );
    }

    #[test]
    fn hooks_agreement_checks_scoped_and_part_traits() {
        let mut global = Hook::sample(
            "sunrise_gameplay::game::native_hooks::native_tick",
            Side::Server,
        );
        global.name = "tick".into();

        let mut scoped = Hook::sample(
            "sunrise_client_gameplay::game::native_hooks::native_add_destroy_effects",
            Side::Client,
        );
        scoped.name = "add_destroy_effects".into();
        scoped.scope = Some(PartScope {
            kind: PartKind::Block,
            key: "state".into(),
        });

        let mut dual = Hook::sample(
            "sunrise_gameplay::game::native_hooks::native_block_break",
            Side::Server,
        );
        dual.name = "block_break".into();
        dual.part = Some(PartKind::Block);

        let catalog = Catalog {
            hooks: vec![global, scoped, dual],
            draw_contexts: Vec::new(),
            general_notes: None,
        };

        let matching = r#"
pub enum HookId {
    Tick,
    AddDestroyEffects,
    BlockBreak,
}
pub trait Hooks {
    fn subscribed(&self) -> &'static [Option<HookId>];
    fn listeners(&self) -> &'static [Listener] { &[] }
    fn register(&self) {}
    fn tick(&self) {}
    fn block_break(&self) {}
}
pub trait BlockPart {
    fn block_subscribed(&self) -> &'static [Option<HookId>];
    fn explosion_resistance_is_pure(&self) -> bool { false }
    fn add_destroy_effects(&self) {}
    fn block_break(&self) {}
}
"#;
        verify_hooks_agreement(&catalog, matching).unwrap();

        // Scoped hook missing from both BlockPart and Hooks is refused.
        let missing_scoped = r#"
pub enum HookId {
    Tick,
    AddDestroyEffects,
    BlockBreak,
}
pub trait Hooks {
    fn subscribed(&self) -> &'static [Option<HookId>];
    fn listeners(&self) -> &'static [Listener] { &[] }
    fn register(&self) {}
    fn tick(&self) {}
    fn block_break(&self) {}
}
pub trait BlockPart {
    fn block_subscribed(&self) -> &'static [Option<HookId>];
    fn block_break(&self) {}
}
"#;
        let err = verify_hooks_agreement(&catalog, missing_scoped).unwrap_err();
        assert!(
            err.contains("add_destroy_effects") && err.contains("BlockPart::add_destroy_effects"),
            "got: {err}"
        );

        // Unscoped hook with `part = Some(Block)` missing from BlockPart is refused.
        let missing_dual_part = r#"
pub enum HookId {
    Tick,
    AddDestroyEffects,
    BlockBreak,
}
pub trait Hooks {
    fn subscribed(&self) -> &'static [Option<HookId>];
    fn tick(&self) {}
    fn block_break(&self) {}
}
pub trait BlockPart {
    fn block_subscribed(&self) -> &'static [Option<HookId>];
    fn add_destroy_effects(&self) {}
}
"#;
        let err = verify_hooks_agreement(&catalog, missing_dual_part).unwrap_err();
        assert!(
            err.contains("block_break") && err.contains("BlockPart::block_break"),
            "got: {err}"
        );

        // Extra undeclared method in a part trait is refused.
        let extra_part = r#"
pub enum HookId {
    Tick,
    AddDestroyEffects,
    BlockBreak,
}
pub trait Hooks {
    fn subscribed(&self) -> &'static [Option<HookId>];
    fn tick(&self) {}
    fn block_break(&self) {}
}
pub trait BlockPart {
    fn block_subscribed(&self) -> &'static [Option<HookId>];
    fn add_destroy_effects(&self) {}
    fn block_break(&self) {}
    fn stray_method(&self) {}
}
"#;
        let err = verify_hooks_agreement(&catalog, extra_part).unwrap_err();
        assert!(
            err.contains("extra generated BlockPart::stray_method"),
            "got: {err}"
        );
    }
}
