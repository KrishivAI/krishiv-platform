// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Plugin`]: a module linked into the binary beside the platform's own. It can add public routes, tables with their
//! migrations, housekeeping work, audit actions and product events.

use std::collections::BTreeSet;
use std::sync::Arc;

use krishiv_platform_api::denials::OBJECT_PARAMS;
use krishiv_platform_api::{ApiRouter, Audit, Listener, MountError, RouteEntry};
use krishiv_platform_store::Store;
use krishiv_platform_store::plugin::{PluginSchema, Purge, is_plugin_name};
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::restore::TableRule;
use krishiv_platform_store::ways_in::valid_method;
use krishiv_platform_types::events::{EventDef, REGISTRY};
use krishiv_platform_types::{AUDIT_ACTIONS, AuditAction};

use super::Extensions;
use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The longest name of an audit action or an event.
const NAME_MAX: usize = 127;

/// A module linked into the binary. Every part but the name has an empty default.
///
/// A route is authenticated, checked, limited and recorded as the platform's own are, from its [`RouteEntry`]. A
/// handler opens its transactions with the [`Store`], so its rows pass the same tenancy policies.
pub trait Plugin: Send + Sync {
    /// Its name: a lower case letter, then lower case letters and digits, at most 20 in all. Its tables are
    /// `ext_<name>_…`.
    fn name(&self) -> &'static str;

    /// Its tables, under the same name; `platformd migrate` makes them.
    fn schema(&self) -> Option<PluginSchema> {
        None
    }

    /// Its routes, all on the public listener.
    fn entries(&self) -> Vec<&'static RouteEntry> {
        Vec::new()
    }

    /// Mounts the handlers of [`Plugin::entries`] on `router`.
    ///
    /// # Errors
    /// [`MountError`] when a handler's entry is unknown to the router.
    fn mount(
        &self,
        router: ApiRouter<PublicState>,
        _store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError> {
        Ok(router)
    }

    /// Its housekeeping work.
    fn work(&self, _store: &Store) -> Vec<Arc<dyn Work>> {
        Vec::new()
    }

    /// The audit actions its routes and work record.
    fn audit_actions(&self) -> &'static [AuditAction] {
        &[]
    }

    /// The product events the console may send for it.
    fn events(&self) -> &'static [EventDef] {
        &[]
    }

    /// The path parameters of its routes that hold an object's UUID, each with the object's kind: a record of a refused
    /// call of such a route names the object. A parameter that is a secret is not here.
    fn object_params(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
}

impl Extensions {
    /// Whether the plug-ins and the sign-in methods can be linked together: names, tables, actions, events and
    /// parameters are well formed, and none is another's or the platform's.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming every fault.
    pub fn check(&self) -> Result<(), ServeError> {
        let mut faults = Vec::new();
        let mut names = BTreeSet::new();
        let mut events: BTreeSet<&str> = REGISTRY.iter().map(|event| event.name).collect();
        let mut params: BTreeSet<&str> = OBJECT_PARAMS
            .iter()
            .copied()
            .flatten()
            .map(|(param, _)| *param)
            .collect();
        let mut actions: BTreeSet<&str> = AUDIT_ACTIONS.iter().map(|entry| entry.action).collect();
        for plugin in &self.plugins {
            let name = plugin.name();
            let mut fault = |text: String| faults.push(format!("the plug-in `{name}`: {text}"));
            if !is_plugin_name(name) {
                fault("its name is not lower case letters and digits, at most 20".to_owned());
            }
            if !names.insert(name) {
                fault("another plug-in has this name".to_owned());
            }
            if let Some(schema) = plugin.schema() {
                if schema.name != name {
                    fault(format!("its schema is named `{}`", schema.name));
                }
                schema.faults().into_iter().for_each(&mut fault);
            }
            for entry in plugin.audit_actions() {
                if !dotted(entry.action) {
                    fault(format!("`{}` is no audit action's name", entry.action));
                }
                if !actions.insert(entry.action) {
                    fault(format!("the audit action `{}` exists", entry.action));
                }
            }
            for event in plugin.events() {
                if !dotted(event.name) {
                    fault(format!("`{}` is no event's name", event.name));
                }
                if !events.insert(event.name) {
                    fault(format!("the event `{}` exists", event.name));
                }
                if !event.beacon {
                    fault(format!(
                        "the console may not send the event `{}`",
                        event.name
                    ));
                }
            }
            for (param, kind) in plugin.object_params() {
                if !word(param) || !word(kind) {
                    fault(format!("`{param}`, `{kind}` is no parameter and kind"));
                }
                if !params.insert(param) {
                    fault(format!("the path parameter `{param}` has a kind"));
                }
            }
            for entry in plugin.entries() {
                let what = format!("{} {}", entry.method, entry.path);
                if entry.listener != Listener::Public {
                    fault(format!("{what} is not on the public listener"));
                }
                let (action, read) = match entry.makes() {
                    Audit::ReadNotRecorded => continue,
                    Audit::Action(action) => (action, false),
                    Audit::AuditedRead(action) => (action, true),
                };
                let own = plugin.audit_actions().iter().find(|a| a.action == action);
                if own.is_none_or(|own| own.audited_read != read) {
                    fault(format!(
                        "{what} records `{action}`, which is not one of its actions of that kind"
                    ));
                }
            }
        }
        let mut methods = BTreeSet::new();
        for method in &self.sign_in {
            let name = method.name();
            if !valid_method(name) {
                faults.push(format!("`{name}` is no name for a sign-in method"));
            }
            if !methods.insert(name) {
                faults.push(format!("two sign-in methods are named `{name}`"));
            }
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(ServeError::Config(faults.join("; ")))
        }
    }

    pub(crate) fn sign_in_names(&self) -> Vec<&'static str> {
        self.sign_in.iter().map(|method| method.name()).collect()
    }

    pub(crate) fn plugin_names(&self) -> Vec<&'static str> {
        self.plugins.iter().map(|p| p.name()).collect()
    }

    /// The plug-ins' schemas, in the order they are linked.
    #[must_use]
    pub fn schemas(&self) -> Vec<PluginSchema> {
        self.plugins.iter().filter_map(|p| p.schema()).collect()
    }

    /// What a restore does with the plug-ins' tables.
    pub(crate) fn restore_rules(&self) -> Vec<TableRule> {
        let tables = self.schemas().into_iter().flat_map(|schema| schema.tables);
        tables.map(|table| table.rule).collect()
    }

    /// The plug-ins' tables that lose the rows of a removed workspace, in order.
    pub(crate) fn purged_tables(&self) -> Vec<&'static str> {
        let tables = self.schemas().into_iter().flat_map(|schema| schema.tables);
        tables
            .filter(|table| table.purge == Purge::Rows)
            .map(|table| table.rule.table)
            .collect()
    }

    pub(crate) fn plugin_entries(&self) -> Vec<&'static RouteEntry> {
        self.plugins.iter().flat_map(|p| p.entries()).collect()
    }

    pub(crate) fn plugin_actions(&self) -> Vec<AuditAction> {
        let actions = self.plugins.iter().flat_map(|p| p.audit_actions());
        actions.copied().collect()
    }

    pub(crate) fn plugin_events(&self) -> Vec<&'static EventDef> {
        self.plugins.iter().flat_map(|p| p.events()).collect()
    }

    /// Each plug-in's parameters, once for each of its own routes that has them.
    pub(crate) fn plugin_params(&self) -> Vec<(&'static RouteEntry, &'static str, &'static str)> {
        let mut params = Vec::new();
        for plugin in &self.plugins {
            for entry in plugin.entries() {
                for (param, kind) in plugin.object_params() {
                    if entry.path.contains(&format!("{{{param}}}")) {
                        params.push((entry, *param, *kind));
                    }
                }
            }
        }
        params
    }

    pub(crate) fn plugin_work(&self, store: &Store) -> Vec<Arc<dyn Work>> {
        self.plugins.iter().flat_map(|p| p.work(store)).collect()
    }

    /// Mounts every plug-in's routes. Out of line: the start's stack is bounded.
    #[inline(never)]
    pub(crate) fn mount_plugins(
        &self,
        router: ApiRouter<PublicState>,
        store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError> {
        self.plugins
            .iter()
            .try_fold(router, |router, plugin| plugin.mount(router, store))
    }
}

/// Lower case letters, digits and `_`, from a letter on.
fn word(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Two or more words with a `.` between them.
fn dotted(text: &str) -> bool {
    text.len() <= NAME_MAX && text.contains('.') && text.split('.').all(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_api::{Credential, Method};
    use krishiv_platform_identity::sign_in_method::{
        Answer, BeginRequest, FinishRequest, MethodError, MethodFuture, ProvenIdentity,
        SignInMethod,
    };
    use krishiv_platform_types::AuditRecords;

    struct Named {
        name: &'static str,
        actions: &'static [AuditAction],
        events: &'static [EventDef],
        params: &'static [(&'static str, &'static str)],
    }

    impl Plugin for Named {
        fn name(&self) -> &'static str {
            self.name
        }
        fn audit_actions(&self) -> &'static [AuditAction] {
            self.actions
        }
        fn events(&self) -> &'static [EventDef] {
            self.events
        }
        fn object_params(&self) -> &'static [(&'static str, &'static str)] {
            self.params
        }
    }

    const fn action(action: &'static str) -> AuditAction {
        AuditAction {
            action,
            operations: &[],
            audited_read: false,
            changes: &[],
            records: AuditRecords::One,
        }
    }

    const fn event(name: &'static str, beacon: bool) -> EventDef {
        EventDef {
            name,
            beacon,
            props: &[],
        }
    }

    const fn named(name: &'static str) -> Named {
        Named {
            name,
            actions: &[],
            events: &[],
            params: &[],
        }
    }

    fn refusal(plugins: Vec<Named>) -> Option<String> {
        let ext = Extensions {
            plugins: plugins.into_iter().map(|p| Arc::new(p) as _).collect(),
            ..Extensions::open()
        };
        ext.check().err().map(|e| e.to_string())
    }

    #[test]
    fn well_formed_plugins_are_linked_together() {
        const ACTIONS: &[AuditAction] = &[action("note.pin"), action("note.tag.add")];
        const EVENTS: &[EventDef] = &[event("note.opened", true)];
        let one = Named {
            actions: ACTIONS,
            events: EVENTS,
            params: &[("pinned", "note")],
            ..named("one")
        };
        assert_eq!(refusal(vec![one, named("two")]), None);
    }

    #[test]
    fn a_sign_in_method_has_a_name_of_its_own() {
        #[derive(Debug)]
        struct Method(&'static str);
        impl SignInMethod for Method {
            fn name(&self) -> &'static str {
                self.0
            }
            fn answer(&self) -> Answer {
                Answer::Query
            }
            fn begin<'a>(&'a self, _: &'a BeginRequest<'a>) -> MethodFuture<'a, String> {
                Box::pin(async { Err(MethodError::Refused("a test")) })
            }
            fn finish<'a>(&'a self, _: &'a FinishRequest<'a>) -> MethodFuture<'a, ProvenIdentity> {
                Box::pin(async { Err(MethodError::Refused("a test")) })
            }
        }
        let refusal = |names: &[&'static str]| {
            let ext = Extensions {
                sign_in: names.iter().map(|n| Arc::new(Method(n)) as _).collect(),
                ..Extensions::open()
            };
            ext.check().err().map(|e| e.to_string())
        };
        assert_eq!(refusal(&["one", "two"]), None);
        let refused = refusal(&["oidc", "one", "one"]).unwrap_or_default();
        assert!(refused.contains("`oidc` is no name"), "{refused}");
        assert!(refused.contains("are named `one`"), "{refused}");
    }

    /// `path` is in routes of the platform too, whose records leave it out.
    #[test]
    fn a_parameter_has_its_kind_on_the_plugins_own_routes_only() {
        static OWN: RouteEntry = RouteEntry::new(
            Method::Put,
            "/api/v1/w/{ws}/test-pages/{path}",
            Credential::Needs {
                verb: "use",
                resource_kind: "workspace",
            },
            Audit::ReadNotRecorded,
        );
        static OTHER: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/test-pages",
            Credential::Needs {
                verb: "use",
                resource_kind: "workspace",
            },
            Audit::ReadNotRecorded,
        );
        struct Pages;
        impl Plugin for Pages {
            fn name(&self) -> &'static str {
                "pages"
            }
            fn entries(&self) -> Vec<&'static RouteEntry> {
                vec![&OWN, &OTHER]
            }
            fn object_params(&self) -> &'static [(&'static str, &'static str)] {
                &[("path", "page"), ("task_key", "page")]
            }
        }
        let ext = Extensions {
            plugins: vec![Arc::new(Pages)],
            ..Extensions::open()
        };
        let params: Vec<_> = ext
            .plugin_params()
            .into_iter()
            .map(|(entry, param, kind)| (entry.path, param, kind))
            .collect();
        assert_eq!(params, [(OWN.path, "path", "page")]);
    }

    #[test]
    fn a_name_of_the_platform_or_of_another_plugin_is_refused() {
        const TAKEN: &[AuditAction] = &[action("audit.search")];
        const EVENT: &[EventDef] = &[event("console.page_view", true)];
        for (case, plugins) in [
            ("has this name", vec![named("one"), named("one")]),
            (
                "the audit action `audit.search` exists",
                vec![Named {
                    actions: TAKEN,
                    ..named("one")
                }],
            ),
            (
                "the event `console.page_view` exists",
                vec![Named {
                    events: EVENT,
                    ..named("one")
                }],
            ),
            (
                "`principal` has a kind",
                vec![Named {
                    params: &[("principal", "note")],
                    ..named("one")
                }],
            ),
        ] {
            let found = refusal(plugins).unwrap_or_default();
            assert!(found.contains(case), "{case}: {found}");
        }
    }

    #[test]
    fn a_malformed_declaration_is_refused() {
        const ACTION: &[AuditAction] = &[action("pin")];
        const EVENT: &[EventDef] = &[event("Note.opened", true)];
        const SERVER: &[EventDef] = &[event("note.made", false)];
        for (case, plugin) in [
            ("its name is not", named("a_b")),
            (
                "`pin` is no audit action",
                Named {
                    actions: ACTION,
                    ..named("one")
                },
            ),
            (
                "`Note.opened` is no event",
                Named {
                    events: EVENT,
                    ..named("one")
                },
            ),
            (
                "may not send the event `note.made`",
                Named {
                    events: SERVER,
                    ..named("one")
                },
            ),
            (
                "is no parameter and kind",
                Named {
                    params: &[("a-b", "note")],
                    ..named("one")
                },
            ),
        ] {
            let found = refusal(vec![plugin]).unwrap_or_default();
            assert!(found.contains(case), "{case}: {found}");
        }
    }
}
