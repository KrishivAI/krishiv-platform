// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv authors
// Copied from krishiv-engine xtask/src/layering.rs (Apache-2.0; see NOTICE), with the walls,
// island and engine-crate rules of the platform layering ADR added.
//! `cargo xtask layering`: enforce the crate layer map (platform layering ADR).
//!
//! Five rules, each: (1) a crate depends only on its own or a lower layer; (2) layer-3 crates
//! never depend on each other outside `l3_edges`; (3) the walls, the `[[forbidden]]` entries of
//! `layers.toml`; (4) a crate on an island path of `licensing.toml` depends only on island crates;
//! (5) the only engine crates (`krishiv`, `krishiv-*` packages that are not workspace members) are
//! those in `engine_allow`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde::Deserialize;

/// The layer of the module crates, which do not depend on each other.
const MODULE_LAYER: u32 = 3;

/// Parsed `layers.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayerMap {
    /// Workspace members exempt from the layer rules (e.g. `xtask`). The island rule still
    /// applies to them.
    #[serde(default)]
    pub(crate) ignore: BTreeSet<String>,
    /// Allowed edges between two module crates (layer 3), as `"from -> to"`.
    /// Module crates meet through `krishiv-platform-api`; the list starts empty.
    #[serde(default)]
    pub(crate) l3_edges: BTreeSet<String>,
    /// Engine crates the platform may link, each a reviewed line.
    #[serde(default)]
    pub(crate) engine_allow: BTreeSet<String>,
    /// Crate name to layer number.
    pub(crate) layers: BTreeMap<String, u32>,
    /// The walls, one entry each.
    #[serde(default)]
    pub(crate) forbidden: Vec<Wall>,
}

/// One wall: packages some crates must not depend on.
///
/// Exactly one of `only_in` and `in` is given. Crate selectors are a crate name, a name prefix
/// ending in `*`, or `layer:N`; a name that is not (yet) a workspace member selects nothing, so a
/// wall can name the crate that a later PR adds. Package patterns are a name or a prefix ending
/// in `*`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wall {
    /// The TA id and letter, printed with each violation.
    pub(crate) ta: String,
    /// The packages behind the wall.
    pub(crate) packages: Vec<String>,
    /// Only these crates may depend on the packages; every other workspace crate is checked.
    /// A path that reaches the packages through one of these crates is allowed.
    #[serde(default)]
    pub(crate) only_in: Option<Vec<String>>,
    /// These crates must never depend on the packages, by any path.
    #[serde(default, rename = "in")]
    pub(crate) in_crates: Option<Vec<String>>,
    /// With `only_in`, the crates the wall applies to (default: every workspace crate).
    #[serde(default)]
    pub(crate) applies_to: Option<Vec<String>>,
    /// Check direct dependencies only.
    #[serde(default)]
    pub(crate) direct: bool,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
    workspace_root: String,
    /// Absent with `cargo metadata --no-deps`.
    resolve: Option<Resolve>,
}

#[derive(Debug, Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Debug, Deserialize)]
struct Node {
    id: String,
    deps: Vec<NodeDep>,
}

#[derive(Debug, Deserialize)]
struct NodeDep {
    pkg: String,
    dep_kinds: Vec<DepKind>,
}

#[derive(Debug, Deserialize)]
struct DepKind {
    /// `null` for normal dependencies, else `"dev"` or `"build"`.
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Package {
    id: String,
    name: String,
    manifest_path: String,
    dependencies: Vec<Dependency>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    name: String,
    /// `null` for normal dependencies, else `"dev"` or `"build"`.
    kind: Option<String>,
}

/// Whether `name` matches `pattern` (a name, or a prefix ending in `*`).
fn matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or(pattern == name, |prefix| name.starts_with(prefix))
}

/// The resolve graph with names, built once per check.
struct Graph<'a> {
    names: HashMap<&'a str, &'a str>,
    /// Package ids of the workspace members: membership goes by id, never by name, so an
    /// outside crate that shares a member's name is still walked and checked.
    members: HashSet<&'a str>,
    nodes: HashMap<&'a str, &'a Node>,
}

impl<'a> Graph<'a> {
    fn new(md: &'a Metadata) -> Result<Self, String> {
        let resolve = md.resolve.as_ref().ok_or(
            "the walls and the engine rule need the resolve graph; run cargo metadata without --no-deps",
        )?;
        Ok(Self {
            names: md
                .packages
                .iter()
                .map(|p| (p.id.as_str(), p.name.as_str()))
                .collect(),
            members: md.workspace_members.iter().map(String::as_str).collect(),
            nodes: resolve.nodes.iter().map(|n| (n.id.as_str(), n)).collect(),
        })
    }

    fn name(&self, id: &str) -> String {
        self.names.get(id).copied().unwrap_or(id).to_owned()
    }

    /// Walks from `root` over normal and build edges (only the first level when `direct`),
    /// not entering a package for which `stop` holds nor going past a banned one, and returns each reachable package
    /// matching `banned` with the path to it. Both predicates get the package's name and
    /// whether it is a workspace member.
    fn find(
        &self,
        root: &'a str,
        direct: bool,
        banned: &dyn Fn(&str, bool) -> bool,
        stop: &dyn Fn(&str, bool) -> bool,
    ) -> Vec<(String, String)> {
        let mut parent: HashMap<&str, &str> = HashMap::new();
        let mut queue = VecDeque::from([root]);
        let mut found = Vec::new();
        while let Some(id) = queue.pop_front() {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            for dep in &node.deps {
                let dev_only = dep
                    .dep_kinds
                    .iter()
                    .all(|k| k.kind.as_deref() == Some("dev"));
                if dev_only || dep.pkg == root || parent.contains_key(dep.pkg.as_str()) {
                    continue;
                }
                parent.insert(&dep.pkg, id);
                let dep_name = self.name(&dep.pkg);
                let member = self.members.contains(dep.pkg.as_str());
                if stop(&dep_name, member) {
                    continue;
                }
                if banned(&dep_name, member) {
                    let mut path = vec![dep_name.clone()];
                    let mut at = id;
                    while at != root {
                        path.push(self.name(at));
                        at = parent.get(at).copied().unwrap_or(root);
                    }
                    path.push(self.name(root));
                    path.reverse();
                    found.push((dep_name, path.join(" -> ")));
                    // One report per path: what the banned package brings in is its own.
                    continue;
                }
                if !direct {
                    queue.push_back(&dep.pkg);
                }
            }
        }
        found
    }
}

/// Checks `cargo metadata` JSON against the layer map and the island paths of `licensing.toml`.
///
/// Returns one human-readable message per violation. Normal and build dependencies are
/// checked; dev-dependencies are not. The walls and the engine rule need the resolve graph
/// (`cargo metadata` without `--no-deps`); its features are all on, so a dependency only a
/// feature brings in is reported too: conservative on purpose.
pub(crate) fn check(
    metadata_json: &str,
    map: &LayerMap,
    island_paths: &[String],
) -> Result<Vec<String>, String> {
    let md: Metadata =
        serde_json::from_str(metadata_json).map_err(|e| format!("invalid cargo metadata: {e}"))?;
    let members: BTreeMap<&str, &Package> = md
        .packages
        .iter()
        .filter(|p| md.workspace_members.contains(&p.id))
        .map(|p| (p.name.as_str(), p))
        .collect();

    let mut errors = layer_rules(&members, map);
    errors.extend(island_rule(&md, &members, island_paths));
    let graph = Graph::new(&md)?;
    errors.extend(wall_rules(&graph, &members, map)?);
    errors.extend(engine_rule(&graph, &members, map));
    errors.sort();
    errors.dedup();
    Ok(errors)
}

/// Rules 1 and 2: layers go down only; modules do not depend on each other.
fn layer_rules(members: &BTreeMap<&str, &Package>, map: &LayerMap) -> Vec<String> {
    let mut errors = Vec::new();
    for (name, pkg) in members {
        if map.ignore.contains(*name) {
            continue;
        }
        let Some(&layer) = map.layers.get(*name) else {
            errors.push(format!(
                "crate `{name}` is not listed in xtask/layers.toml; assign it a layer"
            ));
            continue;
        };
        for dep in &pkg.dependencies {
            if dep.kind.as_deref() == Some("dev") || !members.contains_key(dep.name.as_str()) {
                continue;
            }
            match map.layers.get(&dep.name) {
                None if map.ignore.contains(&dep.name) => {}
                None => errors.push(format!(
                    "crate `{}` (depended on by `{name}`) is not listed in xtask/layers.toml",
                    dep.name
                )),
                Some(&dep_layer) if dep_layer > layer => errors.push(format!(
                    "layering violation: `{name}` (L{layer}) depends on `{}` (L{dep_layer}); \
                     a crate may depend only on crates in the same or a lower layer",
                    dep.name
                )),
                Some(&dep_layer)
                    if layer == MODULE_LAYER
                        && dep_layer == MODULE_LAYER
                        && !map.l3_edges.contains(&format!("{name} -> {}", dep.name)) =>
                {
                    errors.push(format!(
                        "module crate `{name}` depends on module crate `{}`; modules meet through \
                         krishiv-platform-api's traits (or list the edge in l3_edges)",
                        dep.name
                    ));
                }
                Some(_) => {}
            }
        }
    }
    for edge in &map.l3_edges {
        let ok = edge.split_once(" -> ").is_some_and(|(a, b)| {
            map.layers.get(a) == Some(&MODULE_LAYER) && map.layers.get(b) == Some(&MODULE_LAYER)
        });
        if !ok {
            errors.push(format!(
                "l3_edges entry `{edge}` is not `<layer-3 crate> -> <layer-3 crate>`"
            ));
        }
    }
    errors
}

/// Rule 4: a crate on an island path depends (normal, build) only on island crates of the
/// workspace. Outside crates are the licence check's (`deny.toml`).
fn island_rule(
    md: &Metadata,
    members: &BTreeMap<&str, &Package>,
    island_paths: &[String],
) -> Vec<String> {
    let root = md.workspace_root.trim_end_matches('/');
    let on_island = |pkg: &Package| {
        let rel = pkg
            .manifest_path
            .strip_prefix(root)
            .unwrap_or(&pkg.manifest_path)
            .trim_start_matches('/');
        island_paths.iter().any(|p| rel.starts_with(p.as_str()))
    };
    let mut errors = Vec::new();
    for (name, pkg) in members {
        if !on_island(pkg) {
            continue;
        }
        for dep in &pkg.dependencies {
            if dep.kind.as_deref() == Some("dev") {
                continue;
            }
            if let Some(dep_pkg) = members.get(dep.name.as_str())
                && !on_island(dep_pkg)
            {
                errors.push(format!(
                    "island crate `{name}` depends on `{}`, which is not on an island path of \
                     licensing.toml; an island depends only on islands",
                    dep.name
                ));
            }
        }
    }
    errors
}

/// Rule 3: the walls.
fn wall_rules(
    graph: &Graph<'_>,
    members: &BTreeMap<&str, &Package>,
    map: &LayerMap,
) -> Result<Vec<String>, String> {
    let selects = |selectors: &[String], name: &str| {
        selectors.iter().any(|s| match s.strip_prefix("layer:") {
            Some(n) => n
                .parse::<u32>()
                .is_ok_and(|n| map.layers.get(name) == Some(&n)),
            None => matches(s, name),
        })
    };
    let mut errors = Vec::new();
    for wall in &map.forbidden {
        let banned = |name: &str, _member: bool| wall.packages.iter().any(|p| matches(p, name));
        let report = |errors: &mut Vec<String>, krate: &str, found: Vec<(String, String)>| {
            for (pkg, path) in found {
                errors.push(format!(
                    "forbidden dependency ({}): `{krate}` must not depend on `{pkg}` \
                     (xtask/layers.toml [[forbidden]]); path: {path}",
                    wall.ta
                ));
            }
        };
        match (&wall.only_in, &wall.in_crates) {
            (Some(allowed), None) => {
                for (name, pkg) in members {
                    if map.ignore.contains(*name)
                        || selects(allowed, name)
                        || wall
                            .applies_to
                            .as_ref()
                            .is_some_and(|scope| !selects(scope, name))
                    {
                        continue;
                    }
                    // Other workspace crates are checked on their own, so the walk stops at
                    // them: each violation is reported once, at the crate that brings it in.
                    let stop = |dep: &str, member: bool| {
                        selects(allowed, dep) || (member && !banned(dep, member))
                    };
                    report(
                        &mut errors,
                        name,
                        graph.find(&pkg.id, wall.direct, &banned, &stop),
                    );
                }
            }
            (None, Some(denied)) if wall.applies_to.is_none() => {
                for (name, pkg) in members {
                    if map.ignore.contains(*name) || !selects(denied, name) {
                        continue;
                    }
                    report(
                        &mut errors,
                        name,
                        graph.find(&pkg.id, wall.direct, &banned, &|_, _| false),
                    );
                }
            }
            _ => {
                return Err(format!(
                    "[[forbidden]] {}: give exactly one of `only_in` and `in` \
                     (`applies_to` only with `only_in`)",
                    wall.ta
                ));
            }
        }
    }
    Ok(errors)
}

/// Rule 5: engine crates come only from the allow list.
fn engine_rule(
    graph: &Graph<'_>,
    members: &BTreeMap<&str, &Package>,
    map: &LayerMap,
) -> Vec<String> {
    let engine = |name: &str, member: bool| {
        (name == "krishiv" || name.starts_with("krishiv-"))
            && !member
            && !map.engine_allow.contains(name)
    };
    let mut errors = Vec::new();
    for pkg in members.values() {
        let stop = |_: &str, member: bool| member;
        for (krate, path) in graph.find(&pkg.id, false, &engine, &stop) {
            errors.push(format!(
                "engine crate `{krate}` is not in engine_allow of xtask/layers.toml; \
                 path: {path}"
            ));
        }
    }
    errors
}

/// Parses `layers.toml` text.
pub(crate) fn parse_map(text: &str) -> Result<LayerMap, String> {
    toml::from_str(text).map_err(|e| format!("invalid layers.toml: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crate of the test graph: name, path under the root, normal deps, build deps, dev deps.
    struct C(
        &'static str,
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    );

    /// `cargo metadata` JSON for `crates`; names with an empty path are outside packages.
    fn metadata(crates: &[C]) -> String {
        let id = |n: &str| format!("{n} 0.1.0");
        let packages: Vec<_> = crates
            .iter()
            .map(|C(name, path, deps, dev)| {
                let mut d: Vec<_> = deps
                    .iter()
                    .map(|n| serde_json::json!({"name": n, "kind": null}))
                    .collect();
                d.extend(
                    dev.iter()
                        .map(|n| serde_json::json!({"name": n, "kind": "dev"})),
                );
                serde_json::json!({
                    "id": id(name), "name": name, "dependencies": d,
                    "manifest_path": if path.is_empty() {
                        format!("/reg/{name}/Cargo.toml")
                    } else {
                        format!("/ws/{path}/Cargo.toml")
                    },
                })
            })
            .collect();
        let nodes: Vec<_> = crates
            .iter()
            .map(|C(name, _, deps, dev)| {
                let mut d: Vec<_> = deps
                    .iter()
                    .map(|n| serde_json::json!({"pkg": id(n), "dep_kinds": [{"kind": null}]}))
                    .collect();
                d.extend(
                    dev.iter()
                        .map(|n| serde_json::json!({"pkg": id(n), "dep_kinds": [{"kind": "dev"}]})),
                );
                serde_json::json!({"id": id(name), "deps": d})
            })
            .collect();
        let members: Vec<_> = crates
            .iter()
            .filter(|c| !c.1.is_empty())
            .map(|c| id(c.0))
            .collect();
        serde_json::json!({
            "packages": packages, "workspace_members": members, "workspace_root": "/ws",
            "resolve": {"nodes": nodes},
        })
        .to_string()
    }

    const MAP: &str = r#"
        ignore = ["xtask"]
        l3_edges = []
        engine_allow = ["krishiv-jose"]
        [layers]
        krishiv-platform-types = 0
        krishiv-platform-store = 1
        krishiv-platform-telemetry = 1
        krishiv-platform-api = 2
        krishiv-platform-catalog = 3
        krishiv-platform-jobs = 3
        krishiv-router = 4
        platformd = 4
        [[forbidden]]
        ta = "TA3.8 (c)"
        packages = ["sqlx", "krishiv-platform-store"]
        in = ["layer:0", "krishiv-router"]
        [[forbidden]]
        ta = "TA3.8 (d)"
        packages = ["krishiv-jose"]
        in = ["krishiv-router"]
        [[forbidden]]
        ta = "TA3.8 (h)"
        packages = ["opentelemetry*"]
        only_in = ["krishiv-platform-telemetry"]
        [[forbidden]]
        ta = "TA3.8 (i)"
        packages = ["reqwest"]
        only_in = ["krishiv-platform-outbound"]
        applies_to = ["layer:3"]
        direct = true
    "#;

    fn run(crates: &[C]) -> Vec<String> {
        let map = parse_map(MAP).unwrap_or_else(|e| unreachable!("{e}"));
        check(&metadata(crates), &map, &["xtask/".to_owned()])
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// The green skeleton of the tests: every rule holds.
    fn green() -> Vec<C> {
        vec![
            C("krishiv-platform-types", "crates/types", &[], &[]),
            C(
                "krishiv-platform-store",
                "crates/store",
                &["krishiv-platform-types", "sqlx"],
                &[],
            ),
            C(
                "krishiv-platform-telemetry",
                "crates/telemetry",
                &["opentelemetry_sdk"],
                &[],
            ),
            C(
                "krishiv-platform-api",
                "crates/api",
                &["krishiv-platform-store"],
                &[],
            ),
            C(
                "krishiv-platform-catalog",
                "crates/catalog",
                &["krishiv-platform-api"],
                &[],
            ),
            C(
                "krishiv-platform-jobs",
                "crates/jobs",
                &["krishiv-platform-api", "hyper"],
                &[],
            ),
            C(
                "krishiv-router",
                "crates/router",
                &["krishiv-platform-types"],
                &[],
            ),
            C(
                "platformd",
                "crates/platformd",
                &[
                    "krishiv-platform-catalog",
                    "krishiv-platform-telemetry",
                    "krishiv-jose",
                ],
                &["krishiv-platform-jobs"],
            ),
            C("xtask", "xtask", &["serde"], &[]),
            C("sqlx", "", &[], &[]),
            C("opentelemetry_sdk", "", &["opentelemetry"], &[]),
            C("opentelemetry", "", &[], &[]),
            C("krishiv-jose", "", &[], &[]),
            C("hyper", "", &[], &[]),
            C("reqwest", "", &["hyper"], &[]),
            C("serde", "", &[], &[]),
            C("krishiv-session", "", &[], &[]),
        ]
    }

    /// `green()` with `name`'s normal dependencies replaced.
    fn with(name: &str, deps: &'static [&'static str]) -> Vec<C> {
        green()
            .into_iter()
            .map(|c| {
                if c.0 == name {
                    C(c.0, c.1, deps, c.3)
                } else {
                    c
                }
            })
            .collect()
    }

    #[test]
    fn green_skeleton_passes() {
        assert_eq!(run(&green()), Vec::<String>::new());
    }

    #[test]
    fn upward_edge_fails() {
        let e = run(&with("krishiv-platform-types", &["krishiv-platform-api"]));
        assert!(e.iter().any(|m| m.contains("layering violation")), "{e:?}");
    }

    #[test]
    fn module_to_module_edge_fails() {
        let e = run(&with(
            "krishiv-platform-catalog",
            &["krishiv-platform-jobs"],
        ));
        assert!(e.iter().any(|m| m.starts_with("module crate")), "{e:?}");
    }

    #[test]
    fn sqlx_in_router_fails_transitively() {
        let e = run(&with("krishiv-router", &["krishiv-platform-api"]));
        assert!(
            e.iter().any(|m| m.contains(
                "(TA3.8 (c)): `krishiv-router` must not depend on `krishiv-platform-store`"
            ) && m
                .contains("krishiv-router -> krishiv-platform-api -> krishiv-platform-store")),
            "{e:?}"
        );
        let e = run(&with("krishiv-router", &["sqlx"]));
        assert!(
            e.iter()
                .any(|m| m.contains("`krishiv-router` must not depend on `sqlx`")),
            "{e:?}"
        );
    }

    #[test]
    fn jose_in_router_fails() {
        let e = run(&with("krishiv-router", &["krishiv-jose"]));
        assert!(e.iter().any(|m| m.contains("TA3.8 (d)")), "{e:?}");
    }

    #[test]
    fn only_in_wall_allows_paths_through_the_allowed_crate_and_fails_others() {
        // platformd reaches opentelemetry through telemetry: allowed (green). Directly: fails once.
        let e = run(&with(
            "krishiv-platform-api",
            &["krishiv-platform-store", "opentelemetry_sdk"],
        ));
        let hits: Vec<_> = e.iter().filter(|m| m.contains("TA3.8 (h)")).collect();
        assert_eq!(hits.len(), 1, "{e:?}");
        assert!(hits[0].contains("`krishiv-platform-api` must not depend on `opentelemetry_sdk`"));
    }

    #[test]
    fn direct_wall_checks_only_direct_dependencies_in_scope() {
        // A module with reqwest directly fails; platformd (layer 4) is out of the wall's scope.
        let e = run(&with(
            "krishiv-platform-jobs",
            &["krishiv-platform-api", "reqwest"],
        ));
        assert!(e.iter().any(|m| m.contains("TA3.8 (i)")), "{e:?}");
        assert!(
            run(&with("platformd", &["reqwest"]))
                .iter()
                .all(|m| !m.contains("(i)"))
        );
    }

    #[test]
    fn dev_dependencies_are_not_checked() {
        // platformd's dev-dependency on jobs is not a layer or wall edge (green has it).
        let mut g = green();
        g.push(C(
            "krishiv-platform-xdev",
            "crates/xdev",
            &[],
            &["krishiv-session"],
        ));
        let e = run(&g);
        assert!(e.iter().all(|m| !m.contains("engine crate")), "{e:?}");
    }

    #[test]
    fn island_on_an_agpl_crate_fails() {
        let e = run(&with("xtask", &["serde", "krishiv-platform-types"]));
        assert!(
            e.iter()
                .any(|m| m.starts_with("island crate `xtask` depends on `krishiv-platform-types`")),
            "{e:?}"
        );
    }

    #[test]
    fn unlisted_engine_crate_fails() {
        let e = run(&with("krishiv-platform-types", &["krishiv-session"]));
        assert!(
            e.iter()
                .any(|m| m.contains("engine crate `krishiv-session` is not in engine_allow")),
            "{e:?}"
        );
    }

    #[test]
    fn an_outside_crate_named_like_a_member_is_still_walked() {
        // An outside `krishiv-platform-store` (another id) pulls in an engine crate: the walk
        // must enter it, because membership goes by package id, not by name.
        let mut md: serde_json::Value =
            serde_json::from_str(&metadata(&green())).unwrap_or_else(|e| unreachable!("{e}"));
        let outside = "krishiv-platform-store 0.0.9 (registry)";
        let packages = md["packages"]
            .as_array_mut()
            .unwrap_or_else(|| unreachable!("packages"));
        packages.push(serde_json::json!({
            "id": outside, "name": "krishiv-platform-store",
            "dependencies": [{"name": "krishiv-session", "kind": null}],
            "manifest_path": "/reg/krishiv-platform-store-0.0.9/Cargo.toml",
        }));
        packages.push(serde_json::json!({
            "id": "krishiv-session 0.1.0", "name": "krishiv-session", "dependencies": [],
            "manifest_path": "/reg/krishiv-session/Cargo.toml",
        }));
        let nodes = md["resolve"]["nodes"]
            .as_array_mut()
            .unwrap_or_else(|| unreachable!("nodes"));
        nodes.push(serde_json::json!({"id": outside,
            "deps": [{"pkg": "krishiv-session 0.1.0", "dep_kinds": [{"kind": null}]}]}));
        nodes.push(serde_json::json!({"id": "krishiv-session 0.1.0", "deps": []}));
        for node in nodes.iter_mut() {
            if node["id"] == "krishiv-platform-types 0.1.0" {
                node["deps"]
                    .as_array_mut()
                    .unwrap_or_else(|| unreachable!("deps"))
                    .push(serde_json::json!({"pkg": outside, "dep_kinds": [{"kind": null}]}));
            }
        }
        let map = parse_map(MAP).unwrap_or_else(|e| unreachable!("{e}"));
        let e = check(&md.to_string(), &map, &["xtask/".to_owned()])
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Before membership went by id, the walk stopped at the outside crate and said nothing.
        assert!(
            e.iter().any(|m| m
                .contains("engine crate `krishiv-platform-store` is not in engine_allow")
                && m.ends_with("krishiv-platform-types -> krishiv-platform-store")),
            "{e:?}"
        );
    }

    #[test]
    fn a_wall_with_both_or_neither_list_is_refused() {
        let map = parse_map(&format!(
            "{MAP}\n[[forbidden]]\nta = \"x\"\npackages = [\"a\"]\n"
        ))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(check(&metadata(&green()), &map, &[]).is_err());
    }

    #[test]
    fn unknown_keys_and_bad_edges_are_refused() {
        assert!(
            parse_map("[layers]\na = 1\n[[forbidden]]\nta = \"x\"\npackages = []\nonly = []\n")
                .is_err()
        );
        let map = parse_map("l3_edges = [\"a -> b\"]\n[layers]\na = 3\nb = 2\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let e = check(&metadata(&[]), &map, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(e.len(), 1, "{e:?}");
    }
}
