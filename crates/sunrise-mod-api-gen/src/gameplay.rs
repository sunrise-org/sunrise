use crate::catalog::{Catalog, Hook, Side};
use crate::source::{GameDomain, SourceLayout};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum GameplayPackage {
    Common,
    Server,
    Client,
}

const COMMON: GameDomain = GameDomain {
    package: "sunrise-gameplay-common",
    key: "sunrise_gameplay_common",
};
const SERVER: GameDomain = GameDomain {
    package: "sunrise-gameplay",
    key: "sunrise_gameplay",
};
const CLIENT: GameDomain = GameDomain {
    package: "sunrise-client-gameplay",
    key: "sunrise_client_gameplay",
};
pub const GAMEPLAY_LAYOUT: SourceLayout = SourceLayout {
    runtime: crate::source::ENTRY_DOMAIN,
    domains: &[COMMON, SERVER, CLIENT],
    entry: Some("src/entry.rs"),
};

impl GameplayPackage {
    pub(crate) const ALL: [Self; 3] = [Self::Common, Self::Server, Self::Client];

    pub(crate) fn domain(self) -> GameDomain {
        GAMEPLAY_LAYOUT.domains[self as usize]
    }

    pub(crate) fn for_side(side: Side) -> Self {
        match side {
            Side::Both => Self::Common,
            Side::Server => Self::Server,
            Side::Client => Self::Client,
        }
    }

    pub(crate) fn from_library(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|package| package.domain().key == name)
    }

    pub(crate) fn game_type(self) -> &'static str {
        match self {
            Self::Common => "CommonGame",
            Self::Server => "ServerGame",
            Self::Client => "ClientGame",
        }
    }

    pub(crate) fn common(self) -> &'static str {
        match self {
            Self::Common => "crate",
            _ => "::sunrise_gameplay_common",
        }
    }
}

pub(crate) const ROUTING: &str = "crates/sunrise-mod-api-gen/gameplay-routes.toml";
pub(crate) const FIRE: &str = "mod_api_fire_generated.rs";
pub(crate) const GOAL: &str = "mod_api_goal_view_generated.rs";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Routing {
    pub(crate) hooks: BTreeMap<String, HookRoute>,
    pub(crate) host: BTreeMap<GameplayPackage, BTreeMap<String, HostRoute>>,
    pub(crate) items: BTreeMap<GameplayPackage, HostRoute>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HookRoute {
    pub(crate) target: String,
    pub(crate) receiver_type: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Borrow {
    None,
    Shared,
    Mutable,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteKind {
    Local,
    Common,
    SharedTrait,
    SideOperation,
    Static,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostRoute {
    pub(crate) kind: RouteKind,
    pub(crate) owner: String,
    pub(crate) borrow: Borrow,
    /// The callee only decides whether the view is lent (`()` for the view); the forwarder lends `self`.
    #[serde(default)]
    pub(crate) view: bool,
}

thread_local! {
    /// The repository root while forwarders are written: where the game's signatures are read from.
    static FORWARD_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    static LP_METHODS: std::cell::RefCell<std::collections::BTreeMap<GameplayPackage, std::collections::HashMap<String, bool>>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// The crates a package's methods can be defined in: its own and the common one below it.
fn lp_source_crates(package: GameplayPackage) -> &'static [&'static str] {
    match package {
        GameplayPackage::Common => &["sunrise-gameplay-common"],
        GameplayPackage::Server => &["sunrise-gameplay", "sunrise-gameplay-common"],
        GameplayPackage::Client => &["sunrise-client-gameplay", "sunrise-gameplay-common"],
    }
}

/// Whether a package's game method takes the turn as `lp`, and mutably, read from its own crates, not the other side's.
pub(crate) fn takes_lp(package: GameplayPackage, method: &str) -> Option<bool> {
    LP_METHODS.with(|cell| {
        if !cell.borrow().contains_key(&package) {
            let mut found = std::collections::HashMap::new();
            if let Some(root) = FORWARD_ROOT.with(|r| r.borrow().clone()) {
                for krate in lp_source_crates(package) {
                    let mut stack = vec![root.join("crates").join(krate).join("src")];
                    while let Some(dir) = stack.pop() {
                        let Ok(entries) = std::fs::read_dir(&dir) else {
                            continue;
                        };
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if path.is_dir() {
                                stack.push(path);
                            } else if path.extension().is_some_and(|e| e == "rs")
                                && let Ok(text) = std::fs::read_to_string(&path)
                            {
                                scan_lp(&text, &mut found);
                            }
                        }
                    }
                }
            }
            cell.borrow_mut().insert(package, found);
        }
        cell.borrow()
            .get(&package)
            .and_then(|map| map.get(method).copied())
    })
}

fn scan_lp(text: &str, found: &mut std::collections::HashMap<String, bool>) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(i) = text[at..].find("fn ") {
        let start = at + i + 3;
        at = start;
        if start > 3 && (bytes[start - 4].is_ascii_alphanumeric() || bytes[start - 4] == b'_') {
            continue;
        }
        let name_end = text[start..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(text.len(), |n| start + n);
        let name = &text[start..name_end];
        let Some(open) = text[name_end..].find('(').map(|n| name_end + n) else {
            continue;
        };
        if text[name_end..open].contains(['{', ';']) {
            continue;
        }
        let mut depth = 0;
        let mut close = open;
        for (n, c) in text[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = open + n;
                        break;
                    }
                }
                _ => {}
            }
        }
        let params = &text[open..close];
        let owner = enclosing_owner(text, start);
        if params.contains("lp:") && !owner.is_empty() {
            let after = params[params.find("lp:").unwrap() + 3..].trim_start();
            if let Some(rest) = after.strip_prefix('&') {
                let rest = rest.trim_start();
                found.insert(
                    format!("{owner}::{name}"),
                    rest.starts_with("mut ") || (rest.starts_with('\'') && after.contains("mut ")),
                );
            }
        }
        if params[1..].trim_start().starts_with("at:") {
            found.insert(format!("at:{name}"), true);
        }
        if let Some(p) = params.find("lp:") {
            let after = params[p + 3..].trim_start();
            if let Some(rest) = after.strip_prefix('&') {
                let rest = rest.trim_start();
                let mutable =
                    rest.starts_with("mut ") || (rest.starts_with('\'') && after.contains("mut "));
                let entry = found.entry(name.to_owned()).or_insert(false);
                *entry |= mutable;
            }
        }
    }
}

/// The name of the trait or type whose block holds the `fn` at `at`: its header is the last line before it that starts at column 0.
fn enclosing_owner(text: &str, at: usize) -> String {
    let head = &text[..at];
    let mut pos = head.len();
    while let Some(i) = head[..pos].rfind("\n") {
        let line = &head[i + 1..pos];
        let trimmed = line
            .trim_start_matches("pub(crate) ")
            .trim_start_matches("pub ");
        if trimmed.starts_with("trait ") || trimmed.starts_with("impl") {
            let words: Vec<&str> = trimmed
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty())
                .collect();
            let pick = if let Some(f) = words.iter().position(|w| *w == "for") {
                words.get(f.wrapping_sub(1))
            } else {
                words.get(1)
            };
            return pick.map(|w| (*w).to_owned()).unwrap_or_default();
        }
        pos = i;
    }
    String::new()
}

pub(crate) fn set_forward_root(root: &Path) {
    FORWARD_ROOT.with(|r| *r.borrow_mut() = Some(root.to_path_buf()));
    LP_METHODS.with(|c| c.borrow_mut().clear());
}

impl HostRoute {
    pub(crate) fn call(
        &self,
        package: GameplayPackage,
        method: &str,
        args: &str,
    ) -> Result<String, String> {
        use quote::ToTokens;
        let ty: syn::TypePath = syn::parse_str(&self.owner)
            .map_err(|error| format!("{method}: invalid callee owner: {error}"))?;
        let owner = ty.to_token_stream();
        let trait_route = matches!(self.kind, RouteKind::SharedTrait | RouteKind::SideOperation);
        if (self.kind == RouteKind::Static) != (self.borrow == Borrow::None)
            || (trait_route && package == GameplayPackage::Common)
        {
            return Err(format!("{method}: callee kind and receiver disagree"));
        }
        let module = ty
            .path
            .segments
            .iter()
            .next()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        let local = module == "crate";
        let shared = module == package.common().trim_start_matches("::");
        let reachable = match self.kind {
            RouteKind::Local => {
                local
                    && ty
                        .path
                        .segments
                        .last()
                        .is_some_and(|segment| segment.ident == package.game_type())
            }
            RouteKind::Common | RouteKind::SharedTrait | RouteKind::SideOperation => shared,
            RouteKind::Static => local || shared,
        };
        if !reachable || ty.qself.is_some() {
            return Err(format!(
                "{method}: callee owner is outside the target's dependency graph"
            ));
        }
        // The game's side answers through its view (`ServerAt`/`ClientAt`): `self.g` is the game and `self.lp` the turn.
        let view = package != GameplayPackage::Common;
        let receiver = match (self.kind, self.borrow, package) {
            (_, Borrow::None, _) => None,
            (RouteKind::Common, Borrow::Shared, _) if view => Some("&self.g.common"),
            (RouteKind::Common, Borrow::Mutable, _) if view => Some("&mut self.g.common"),
            (_, Borrow::Shared, _) if view => Some("self.g"),
            (_, Borrow::Mutable, _) if view => Some("&mut *self.g"),
            _ => Some("self"),
        };
        let by_view = view && takes_lp(package, &format!("at:{method}")).is_some();
        let receiver = if by_view { Some("self") } else { receiver };
        let owner_name = ty
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        let lp = match (
            receiver,
            view && !by_view,
            takes_lp(package, &format!("{owner_name}::{method}"))
                .or_else(|| takes_lp(package, method)),
        ) {
            (Some(_), true, Some(mutable)) => Some(match (self.kind, mutable) {
                (RouteKind::Common, true) => "&mut self.lp.common",
                (RouteKind::Common, false) => "&self.lp.common",
                (_, true) => "&mut *self.lp",
                (_, false) => "self.lp",
            }),
            _ => None,
        };
        let args = match (receiver, args.is_empty()) {
            (None, _) => args.to_owned(),
            (Some(receiver), true) => match lp {
                Some(lp) => format!("{receiver}, {lp}"),
                None => receiver.to_owned(),
            },
            (Some(receiver), false) => match lp {
                Some(lp) => format!("{receiver}, {lp}, {args}"),
                None => format!("{receiver}, {args}"),
            },
        };
        if trait_route {
            let game = package.game_type();
            Ok(format!(
                "<crate::game::{game}<'_> as {owner}>::{method}({args})"
            ))
        } else {
            if ty
                .path
                .segments
                .last()
                .is_some_and(|segment| !segment.arguments.is_empty())
            {
                Ok(format!("<{owner}>::{method}({args})"))
            } else {
                Ok(format!("{owner}::{method}({args})"))
            }
        }
    }
}

impl Routing {
    pub(crate) fn load(root: &Path) -> Result<Self, String> {
        Self::load_tracked(root, &mut crate::Inputs::default())
    }

    pub(crate) fn load_tracked(root: &Path, inputs: &mut crate::Inputs) -> Result<Self, String> {
        let path = root.join(ROUTING);
        let text = inputs
            .read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub(crate) fn host_route(&self, package: GameplayPackage, key: &str) -> Option<&HostRoute> {
        self.host.get(&package)?.get(key)
    }

    pub(crate) fn catalog(&self, root: &Path) -> Result<Catalog, String> {
        self.catalog_tracked(root, &mut crate::Inputs::default())
    }

    pub(crate) fn catalog_tracked(
        &self,
        root: &Path,
        inputs: &mut crate::Inputs,
    ) -> Result<Catalog, String> {
        let mut catalog = Catalog::load_tracked(root, inputs)?;
        for hook in &mut catalog.hooks {
            if let Some(route) = self.hooks.get(&hook.name) {
                hook.target.clone_from(&route.target);
                hook.receiver_type.clone_from(&route.receiver_type);
            } else {
                hook.apply_gameplay_default();
            }
        }
        Ok(catalog)
    }
}

#[derive(Serialize)]
pub struct RoutingIssue {
    pub entry: String,
    pub target: GameplayPackage,
    pub kind: &'static str,
    pub reason: String,
}

#[derive(Default, Serialize)]
pub struct GameplayAudit {
    pub routes: BTreeMap<GameplayPackage, BTreeMap<&'static str, usize>>,
    pub files: BTreeMap<GameplayPackage, Vec<&'static str>>,
    pub issues: Vec<RoutingIssue>,
    pub entries: BTreeMap<GameplayPackage, BTreeMap<String, &'static str>>,
}

impl GameplayAudit {
    pub(crate) fn count(&mut self, target: GameplayPackage, entry: &str, kind: &'static str) {
        self.entries
            .entry(target)
            .or_default()
            .insert(entry.into(), kind);
        *self
            .routes
            .entry(target)
            .or_default()
            .entry(kind)
            .or_default() += 1;
    }

    pub(crate) fn issue(
        &mut self,
        target: GameplayPackage,
        entry: &str,
        kind: &'static str,
        reason: String,
    ) {
        self.issues.push(RoutingIssue {
            entry: entry.into(),
            target,
            kind,
            reason,
        });
    }
}

pub fn audit_gameplay(root: &Path, out: &Path) -> Result<GameplayAudit, String> {
    set_forward_root(root);
    let routing = Routing::load(root)?;
    let catalog = routing.catalog(root)?;
    let areas = crate::host::load(root)?;
    let mut audit = GameplayAudit::default();
    for package in GameplayPackage::ALL {
        let files = plan(&routing, &catalog, &areas, package, &mut audit)?;
        let dir = out.join(package.domain().package);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for (name, code) in &files {
            crate::write_if_changed(dir.join(name), code).map_err(|e| e.to_string())?;
        }
        audit
            .files
            .insert(package, files.into_iter().map(|(name, _)| name).collect());
    }
    Ok(audit)
}

pub(crate) fn generate_tracked(
    root: &Path,
    package: GameplayPackage,
    inputs: &mut crate::Inputs,
) -> Result<Vec<(&'static str, String)>, String> {
    set_forward_root(root);
    for krate in lp_source_crates(package) {
        inputs.record_existing(root.join("crates").join(krate).join("src"));
    }
    let routing = Routing::load_tracked(root, inputs)?;
    let catalog = routing.catalog_tracked(root, inputs)?;
    let areas = crate::host::load_tracked(root, inputs)?;
    let mut audit = GameplayAudit::default();
    let files = plan(&routing, &catalog, &areas, package, &mut audit)?;
    if !audit.issues.is_empty() {
        return Err(audit
            .issues
            .into_iter()
            .map(|issue| format!("{}: {}", issue.entry, issue.reason))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    Ok(files)
}

pub(crate) fn host_source(root: &Path, package: GameplayPackage) -> Result<String, String> {
    set_forward_root(root);
    let routing = Routing::load(root)?;
    let areas = crate::host::load(root)?;
    let mut audit = GameplayAudit::default();
    let host = crate::host::gameplay_forwarders(&areas, package, &routing, &mut audit)?;
    if let Some(issue) = audit.issues.first() {
        return Err(format!("{}: {}", issue.entry, issue.reason));
    }
    Ok(format!("mod generated {{\n{host}\n}}\n"))
}

fn plan(
    routing: &Routing,
    catalog: &Catalog,
    areas: &[crate::host::Area],
    package: GameplayPackage,
    audit: &mut GameplayAudit,
) -> Result<Vec<(&'static str, String)>, String> {
    let fire = fire(catalog, package, audit)?;
    let host = crate::host::gameplay_forwarders(areas, package, routing, audit)?;
    let mut files = vec![
        (
            crate::build::HOST_OUTPUT,
            format!("mod generated {{\n{host}\n}}\n"),
        ),
        (FIRE, fire),
    ];
    if package == GameplayPackage::Server {
        files.push((GOAL, crate::host::generate_gameplay_goal_view(areas)?));
    }
    for (name, code) in &mut files {
        let parsed =
            syn::parse_file(code).map_err(|error| format!("{package:?}/{name}: {error}"))?;
        if *name == FIRE {
            *code = prettyplease::unparse(&parsed);
        }
    }
    Ok(files)
}

fn fire(
    catalog: &Catalog,
    package: GameplayPackage,
    audit: &mut GameplayAudit,
) -> Result<String, String> {
    let mut fire = Vec::new();
    for hook in &catalog.hooks {
        let target = match hook.gameplay_binding() {
            Ok(Some(binding)) => binding,
            Ok(None) if hook.target.starts_with("sunrise_client::game::") => {
                if GameplayPackage::for_side(hook.side) == package {
                    audit.issue(
                        package,
                        &hook.name,
                        "hook",
                        format!(
                            "legacy binding {} needs its defining package and module",
                            hook.target
                        ),
                    );
                }
                continue;
            }
            Ok(None) => continue,
            Err(reason) => {
                if hook
                    .target
                    .split("::")
                    .next()
                    .and_then(GameplayPackage::from_library)
                    .unwrap_or_else(|| GameplayPackage::for_side(hook.side))
                    == package
                {
                    audit.issue(package, &hook.name, "hook", reason);
                }
                continue;
            }
        };
        if target.package != package {
            continue;
        }
        if hook.dispatch == crate::catalog::DispatchStyle::Direct {
            audit.count(package, &hook.name, "hook_direct");
            continue;
        }
        match crate::dispatch::emit(std::iter::once(hook), &catalog.draw_contexts, true) {
            Ok(mut output) => {
                audit.count(package, &hook.name, target.kind.label());
                fire.append(&mut output.fire);
            }
            Err(reason) => audit.issue(package, &hook.name, "hook", reason),
        }
    }
    Ok(crate::dispatch::render_fire(&fire))
}

pub(crate) fn validate_shared_hook(
    hook: &Hook,
    package: Option<GameplayPackage>,
    contexts: &[crate::catalog::DrawContext],
) -> Result<(), String> {
    if package == Some(GameplayPackage::Common)
        && hook.call.iter().any(|(_, ty)| {
            syn::parse_str(ty).is_ok_and(|ty| crate::DrawContext::of(contexts, &ty).is_some())
        })
    {
        return Err(format!(
            "{}: common gameplay cannot borrow a client drawing surface",
            hook.name
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
