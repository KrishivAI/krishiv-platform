// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A plan of a project for a target: what the request may hold, the target's rows that the first plan makes, the
//! comparison of [`crate::compare`], and the stored plan that a deployment applies.
//!
//! The platform reads no YAML: the command line sends the resolved resources, and each passes the `check` of its kind.
//! A plan with any problem is not stored and makes nothing. A kind that this platform does not serve is such a
//! problem, so until a crate serves one, only a plan without resources is stored.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use krishiv_platform_api::project_kind::{KindAction, ProjectKind};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::secret_match::{find_secret, is_secret_name};
use krishiv_platform_types::{FieldProblem, PersonId, PlatformId, ServicePrincipalId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::compare::{Action, Compared, Declared};
use crate::room::Hash;

/// The most resources in a plan.
pub const RESOURCES: usize = 200;

/// The largest plan request, and the largest resolved set.
pub const PLAN_BYTES: usize = 2 * 1024 * 1024;

/// The live plans of a target. The next one takes the place of the oldest.
pub const LIVE_PLANS: i64 = 50;

/// The projects of a workspace.
pub const PROJECTS: i64 = 100;

/// The target names of a workspace, shared and per person together.
pub const TARGET_NAMES: i64 = 200;

/// The rows of per-person targets in a workspace.
pub const PERSON_ROWS: i64 = 1_000;

/// How long a plan can be deployed, in hours.
pub const PLAN_HOURS: i32 = 24;

/// The class of the answer to a plan that names a bundle its maker has not uploaded, or no longer has. The command
/// line uploads it again.
pub const BUNDLE_GONE: &str = "KRISHIV_PROJECT_BUNDLE_GONE";

/// The class of the `409` of a shared target that another person owns, to someone who may make targets.
pub const TARGET_TAKEN: &str = "KRISHIV_PROJECT_TARGET_TAKEN";

/// The longest parameter value.
const PARAM_BYTES: usize = 4_096;

/// The longest address, as `managed_objects` takes it.
const ADDRESS_BYTES: usize = 512;

/// The body of `deployments:plan`: a project, or a rollback alone.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    /// The uploaded bundle, `sha256:` and its SHA-256.
    #[serde(default)]
    pub bundle: Option<String>,
    /// Every parameter with the value the resources were resolved with.
    #[serde(default)]
    pub params: Option<BTreeMap<String, String>>,
    /// The resolved resources.
    #[serde(default)]
    pub resources: Option<Vec<ResourceBody>>,
    /// The identity the target's jobs run as: the caller's own id or a service principal's. Absent, the deployer.
    #[serde(default)]
    pub run_as: Option<String>,
    /// `per-user` for a target with a row for each person. Absent, a shared target.
    #[serde(default)]
    pub isolate: Option<String>,
    /// A plan of going back to an earlier deployment. Not served yet.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub rollback: Option<Value>,
}

/// One resolved resource.
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceBody {
    /// `<kind>/<name>`.
    pub address: String,
    /// What the kind's own routes take, as the command line resolved it.
    #[schema(value_type = Object)]
    pub spec: Value,
}

/// A plan, as `deployments:plan` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectPlan {
    /// The plan's id, which a deployment names.
    pub id: String,
    /// The target's name.
    pub target: String,
    /// The version of the current deployment; null for a first deploy.
    pub base: Option<String>,
    /// The current deployment; null for a first deploy.
    pub base_deployment: Option<String>,
    /// The version this plan deploys.
    pub version: String,
    /// The deployment a rollback goes back to; null for a plan of a project.
    pub rollback_to: Option<String>,
    /// The changes, in the order in which a deployment makes them.
    pub changes: Vec<PlanChange>,
    /// What changed since the last deployment that no deployment made.
    pub drift: Vec<PlanDrift>,
    /// The jobs whose identity changes.
    pub identities: Vec<PlanIdentity>,
    /// What a rollback leaves although its version does not declare it, by address.
    pub kept: Vec<String>,
    /// Whether a deployment would change and record nothing: the same version, resources and identity, no drift, the
    /// plan's maker the person who made the last deployment, and that deployment `done`. The deploy decides again
    /// with its own deployer.
    pub unchanged: bool,
    /// Until when it can be deployed.
    pub expires_at: String,
}

/// One change of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PlanChange {
    /// The object's address.
    pub address: String,
    /// `create`, `update` or `delete`.
    #[schema(value_type = String)]
    pub action: Action,
    /// For an update, the managed fields that change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// A difference that no deployment made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PlanDrift {
    /// The object's address.
    pub address: String,
    /// The field; absent if the object is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Whether the deployment leaves it as it is.
    pub kept: bool,
}

/// A job whose identity changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PlanIdentity {
    /// The job's address.
    pub address: String,
    /// Whom it runs as now.
    pub from: String,
    /// Whom it runs as after the deployment.
    pub to: String,
}

/// A request that passed [`read`]: what the transaction works with.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// The bundle's hash.
    pub bundle: Hash,
    /// The parameters.
    pub params: BTreeMap<String, String>,
    /// The declared resources, each checked by its kind, by address.
    pub declared: Vec<Declared>,
    /// The identity, if one was named.
    pub run_as: Option<Uuid>,
    /// Whether the target has a row for each person.
    pub per_person: bool,
    /// The resolved set as it is stored: the parameters and the resources, in the order of their addresses.
    pub resolved: Vec<u8>,
}

/// A request with problems: every problem, and what the comparison needs to find more of them in the same answer.
#[derive(Debug)]
pub struct Refused {
    /// Every problem `read` found, each with its field.
    pub problems: Vec<FieldProblem>,
    /// The resources that passed their kind's check, by address: the route still looks for the names of these that
    /// another object holds, so that one `400` lists those problems too.
    pub declared: Vec<Declared>,
    /// Whether the target has a row for each person, as far as the request says.
    pub per_person: bool,
}

impl From<Refused> for Vec<FieldProblem> {
    fn from(refused: Refused) -> Self {
        refused.problems
    }
}

/// The kinds this platform serves, by the first part of an address.
pub type Kinds = BTreeMap<&'static str, Arc<dyn ProjectKind>>;

/// Checks `request` from `caller`, whose suffix on a per-person target is `suffix`.
///
/// # Errors
/// Every problem, each with its field, and the resources that passed their checks.
pub fn read(
    request: PlanRequest,
    caller: Uuid,
    suffix: Option<&str>,
    kinds: &Kinds,
) -> Result<Wanted, Refused> {
    let mut problems = Vec::new();
    let mut problem = |field: &str, text: &str| {
        problems.push(FieldProblem {
            field: field.to_owned(),
            problem: text.to_owned(),
        });
    };
    if request.rollback.is_some() {
        problem(
            "rollback",
            "is not served yet: a rollback plan needs a deployment to go back to, and no route makes one yet",
        );
        let project_fields = [
            request.bundle.is_some(),
            request.params.is_some(),
            request.resources.is_some(),
            request.isolate.is_some(),
        ];
        if project_fields.contains(&true) {
            problem(
                "rollback",
                "comes alone: `bundle`, `params`, `resources` and `isolate` are those of a plan of a project",
            );
        }
        return Err(Refused {
            problems,
            declared: Vec::new(),
            per_person: false,
        });
    }
    let bundle = match request.bundle.as_deref().map(crate::routes::version_of) {
        Some(Some(hash)) => Some(hash),
        Some(None) => {
            problem(
                "bundle",
                "is `sha256:` and the bundle's SHA-256 in 64 lower case hexadecimal digits",
            );
            None
        }
        None => {
            problem("bundle", "is required: the version of an uploaded bundle");
            None
        }
    };
    let per_person = match request.isolate.as_deref() {
        None => false,
        Some("per-user") => true,
        Some("per-pr") => {
            problem("isolate", "`per-pr` is not served yet");
            false
        }
        Some(_) => {
            problem("isolate", "is `per-user` or absent");
            false
        }
    };
    let params = request.params.unwrap_or_default();
    for (name, value) in &params {
        // Neither the value nor a name that is itself a secret is echoed.
        if find_secret(name).is_some() {
            problem(
                "params",
                "a parameter's name looks like a secret; a project keeps no secrets",
            );
            continue;
        }
        if !is_param_name(name) {
            problem(
                &format!("params.{name}"),
                "a name starts with a letter or `_` and has at most 64 of letters, digits and `_`",
            );
        }
        if value.len() > PARAM_BYTES {
            problem(&format!("params.{name}"), "has at most 4096 bytes");
        }
        if is_secret_name(name) || find_secret(value).is_some() {
            problem(
                &format!("params.{name}"),
                "looks like a secret; a project keeps no secrets: read it from a secret store when the job runs",
            );
        }
    }
    let run_as = match request.run_as.as_deref().map(|text| identity(text, caller)) {
        Some(Ok(id)) => Some(id),
        Some(Err(text)) => {
            problem("run_as", text);
            None
        }
        None => None,
    };
    let resources = request.resources.unwrap_or_default();
    if resources.len() > RESOURCES {
        problem("resources", "has at most 200 resources");
    }
    let mut declared: Vec<Declared> = Vec::new();
    let mut seen = BTreeSet::new();
    for resource in &resources {
        let at = format!("resources.{}", resource.address);
        let Some((kind, name)) = address_of(&resource.address) else {
            problem(
                &at,
                "an address is `<kind>/<name>`, at most 512 bytes, without control characters",
            );
            continue;
        };
        if !seen.insert(resource.address.as_str()) {
            problem(&at, "is declared twice");
            continue;
        }
        let Some(of_kind) = kinds.get(kind) else {
            problem(
                &at,
                &format!("a project cannot deploy objects of the kind `{kind}` yet"),
            );
            continue;
        };
        match of_kind.check(name, &resource.spec) {
            Ok(fields) => declared.push(Declared {
                address: resource.address.clone(),
                kind: kind.to_owned(),
                fields,
            }),
            Err(found) => {
                for p in found {
                    problem(&format!("{at}.spec.{}", p.field), &p.problem);
                }
            }
        }
    }
    if per_person {
        match suffix {
            Some(suffix) => {
                for p in own_names(&resources, suffix) {
                    problem(&p.field, &p.problem);
                }
            }
            None => problem(
                "isolate",
                "needs your suffix first: `POST /api/v1/w/{ws}/projects:suffix` answers it",
            ),
        }
    }
    declared.sort_by(|a, b| a.address.cmp(&b.address));
    let Some(bundle) = bundle.filter(|_| problems.is_empty()) else {
        return Err(Refused {
            problems,
            declared,
            per_person,
        });
    };
    let resolved = resolved_set(&params, &resources);
    if resolved.len() > PLAN_BYTES {
        return Err(Refused {
            problems: vec![FieldProblem {
                field: "resources".to_owned(),
                problem: "with the parameters, they have at most 2 MiB".to_owned(),
            }],
            declared,
            per_person,
        });
    }
    Ok(Wanted {
        bundle,
        params,
        declared,
        run_as,
        per_person,
        resolved,
    })
}

/// The resolved set as it is stored: `{"params": {..}, "resources": [{"address", "spec"}, ..]}`, the resources in the
/// order of their addresses. Built as a value, so it cannot fail.
fn resolved_set(params: &BTreeMap<String, String>, resources: &[ResourceBody]) -> Vec<u8> {
    let params: serde_json::Map<String, Value> = params
        .iter()
        .map(|(name, value)| (name.clone(), Value::from(value.as_str())))
        .collect();
    let mut sorted: Vec<&ResourceBody> = resources.iter().collect();
    sorted.sort_by(|a, b| a.address.cmp(&b.address));
    let resources: Vec<Value> = sorted
        .into_iter()
        .map(|r| {
            let mut one = serde_json::Map::new();
            one.insert("address".to_owned(), Value::from(r.address.as_str()));
            one.insert("spec".to_owned(), r.spec.clone());
            Value::Object(one)
        })
        .collect();
    let mut set = serde_json::Map::new();
    set.insert("params".to_owned(), Value::Object(params));
    set.insert("resources".to_owned(), Value::Array(resources));
    Value::Object(set).to_string().into_bytes()
}

/// The kind and the name of `address`.
fn address_of(address: &str) -> Option<(&str, &str)> {
    let (kind, name) = address.split_once('/')?;
    let fits = address.len() <= ADDRESS_BYTES && !address.chars().any(char::is_control);
    (fits && !kind.is_empty() && !name.is_empty()).then_some((kind, name))
}

fn is_param_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The principal `text` names as the identity: the caller, or a service principal.
fn identity(text: &str, caller: Uuid) -> Result<Uuid, &'static str> {
    if let Ok(person) = text.parse::<PersonId>() {
        return (person.as_uuid() == caller)
            .then(|| person.as_uuid())
            .ok_or("a person can name only themself; name a service principal (`sp_...`)");
    }
    text.parse::<ServicePrincipalId>()
        .map(|sp| sp.as_uuid())
        .map_err(|_| "is your own id (`usr_...`) or a service principal's (`sp_...`)")
}

/// On a per-person target: a declared name that is not the caller's own. A schema, job, compute and secret end in
/// `_<suffix>`; a table is in a schema that the same plan declares.
fn own_names(resources: &[ResourceBody], suffix: &str) -> Vec<FieldProblem> {
    let ending = format!("_{suffix}");
    let schemas: BTreeSet<&str> = resources
        .iter()
        .filter_map(|r| r.address.strip_prefix("schema/"))
        .collect();
    let mut problems = Vec::new();
    for resource in resources {
        let Some((kind, name)) = address_of(&resource.address) else {
            continue;
        };
        let field = format!("resources.{}", resource.address);
        if kind == "table" {
            let schema = name.rsplit_once('.').map(|(schema, _)| schema);
            if !schema.is_some_and(|schema| schemas.contains(schema)) {
                problems.push(FieldProblem {
                    field,
                    problem: "on a target with a row for each person, a table is in a schema that the plan declares"
                        .to_owned(),
                });
            }
        } else {
            let last = name.rsplit('.').next().unwrap_or(name);
            if !last.ends_with(&ending) {
                problems.push(FieldProblem {
                    field,
                    problem: format!(
                        "on a target with a row for each person, the name ends in `{ending}`"
                    ),
                });
            }
        }
    }
    problems
}

/// The action of a change, as a kind is asked for its rights.
#[must_use]
pub fn kind_action(action: Action) -> KindAction {
    match action {
        Action::Create => KindAction::Create,
        Action::Update => KindAction::Update,
        Action::Delete => KindAction::Delete,
    }
}

/// What the stored plan keeps of `compared`, for the deployment to apply and compare again.
#[must_use]
pub fn stored_changes(compared: &Compared) -> Value {
    let same: Vec<Value> = compared
        .same
        .iter()
        .map(|s| {
            serde_json::json!({
                "address": s.address,
                "kind": s.kind,
                "object_id": s.id,
                "seen": s.seen,
            })
        })
        .collect();
    serde_json::json!({
        "changes": compared.changes,
        "same": same,
        "kept": compared.kept,
        "taken_again": compared.taken_again,
    })
}

/// The answer's lists from `compared`.
#[must_use]
pub fn answer_lists(compared: &Compared) -> (Vec<PlanChange>, Vec<PlanDrift>) {
    let changes = compared
        .changes
        .iter()
        .map(|c| PlanChange {
            address: c.address.clone(),
            action: c.action,
            fields: c.fields.clone(),
        })
        .collect();
    let drift = compared
        .drift
        .iter()
        .map(|d| PlanDrift {
            address: d.address.clone(),
            field: d.field.clone(),
            kept: d.kept,
        })
        .collect();
    (changes, drift)
}

/// A row this build cannot have written.
pub(crate) fn odd(what: &str) -> StoreError {
    StoreError::Refused(format!("the stored project deployments hold {what}"))
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::project_kind::{
        KindChange, KindFuture, KindObject, ManagedFields, NeededRight,
    };
    use krishiv_platform_store::TenantTx;
    use serde_json::json;

    use super::*;

    /// A kind whose spec is an object of string fields; `bad` is a problem.
    struct Schema;

    impl ProjectKind for Schema {
        fn kind(&self) -> &'static str {
            "schema"
        }

        fn check(&self, _name: &str, spec: &Value) -> Result<ManagedFields, Vec<FieldProblem>> {
            let map = spec.as_object().ok_or_else(|| {
                vec![FieldProblem {
                    field: "spec".to_owned(),
                    problem: "is an object".to_owned(),
                }]
            })?;
            if map.contains_key("bad") {
                return Err(vec![FieldProblem {
                    field: "bad".to_owned(),
                    problem: "is not a field".to_owned(),
                }]);
            }
            Ok(map.clone().into_iter().collect())
        }

        fn read<'a>(&'a self, _: &'a mut TenantTx, _: Uuid) -> KindFuture<'a, Option<KindObject>> {
            Box::pin(async { Ok(None) })
        }

        fn named<'a>(&'a self, _: &'a mut TenantTx, _: &'a str) -> KindFuture<'a, Option<Uuid>> {
            Box::pin(async { Ok(None) })
        }

        fn rights(&self, _: &str, _: KindAction, _: &str) -> Vec<NeededRight> {
            Vec::new()
        }

        fn lock<'a>(&'a self, _: &'a mut TenantTx, _: Uuid) -> KindFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn apply<'a>(
            &'a self,
            _: &'a mut TenantTx,
            _: KindChange<'a>,
        ) -> KindFuture<'a, Option<KindObject>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn kinds() -> Kinds {
        let schema: Arc<dyn ProjectKind> = Arc::new(Schema);
        Kinds::from([("schema", schema)])
    }

    const V: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    fn request(doc: Value) -> PlanRequest {
        serde_json::from_value(doc).unwrap_or_default()
    }

    /// The problems of a request that should not pass; none if it passed.
    fn refused(answer: Result<Wanted, Refused>) -> Vec<FieldProblem> {
        answer.err().map(|r| r.problems).unwrap_or_default()
    }

    fn fields(problems: &[FieldProblem]) -> Vec<&str> {
        problems.iter().map(|p| p.field.as_str()).collect()
    }

    #[test]
    fn unknown_fields_are_refused() {
        let parsed: Result<PlanRequest, _> =
            serde_json::from_value(json!({"bundle": V, "moved": {}}));
        assert!(parsed.is_err());
        let parsed: Result<PlanRequest, _> = serde_json::from_value(
            json!({"bundle": V, "resources": [{"address": "schema/a", "spec": {}, "owner": "x"}]}),
        );
        assert!(parsed.is_err());
    }

    #[test]
    fn a_plan_without_resources_passes_and_its_set_is_in_address_order()
    -> Result<(), Vec<FieldProblem>> {
        let caller = Uuid::new_v4();
        let doc = json!({"bundle": V, "params": {"env": "prod"}, "resources": [
            {"address": "schema/w.b", "spec": {"x": "1"}},
            {"address": "schema/w.a", "spec": {}},
        ]});
        let wanted = read(request(doc), caller, None, &kinds())?;
        assert_eq!(wanted.bundle, [0; 32]);
        assert!(!wanted.per_person);
        assert_eq!(wanted.run_as, None);
        let addresses: Vec<_> = wanted.declared.iter().map(|d| d.address.as_str()).collect();
        assert_eq!(addresses, ["schema/w.a", "schema/w.b"]);
        let resolved: Value = serde_json::from_slice(&wanted.resolved).unwrap_or_default();
        assert_eq!(resolved["resources"][0]["address"], "schema/w.a");
        assert_eq!(resolved["params"], json!({"env": "prod"}));
        Ok(())
    }

    #[test]
    fn every_problem_is_answered_at_once() {
        let caller = Uuid::new_v4();
        let other = PersonId::from_uuid(Uuid::new_v4()).to_string();
        let doc = json!({"bundle": "latest", "params": {"1x": "v"}, "run_as": other, "isolate": "per-pr",
        "resources": [
            {"address": "job/nightly", "spec": {}},
            {"address": "schema/a", "spec": {"bad": 1}},
            {"address": "schema/a", "spec": {}},
            {"address": "noslash", "spec": {}},
        ]});
        let problems = refused(read(request(doc), caller, None, &kinds()));
        assert_eq!(
            fields(&problems),
            [
                "bundle",
                "isolate",
                "params.1x",
                "run_as",
                "resources.job/nightly",
                "resources.schema/a.spec.bad",
                "resources.schema/a",
                "resources.noslash",
            ]
        );
        assert!(
            problems[4].problem.contains("kind `job`"),
            "{:?}",
            problems[4]
        );
    }

    #[test]
    fn a_parameter_that_looks_like_a_secret_is_refused_and_not_echoed() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.\
                   dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let key = "sk-ant-api03-abcdefghij0123456789abcdefghij";
        let doc = json!({"bundle": V, "params": {
            "db_url": "postgres://app:hunter2@db:5432/x",
            "anthropic": key,
            "session": jwt,
            "password": "x",
            "env": "prod",
        }});
        let problems = refused(read(request(doc), Uuid::nil(), None, &kinds()));
        assert_eq!(
            fields(&problems),
            [
                "params.anthropic",
                "params.db_url",
                "params.password",
                "params.session"
            ]
        );
        let text = format!("{problems:?}");
        for secret in ["hunter2", key, jwt] {
            assert!(!text.contains(secret), "{text}");
        }
        // A name that is itself a secret is not named.
        let doc = json!({"bundle": V, "params": {key: "v"}});
        let problems = refused(read(request(doc), Uuid::nil(), None, &kinds()));
        assert!(fields(&problems).contains(&"params"), "{problems:?}");
        assert!(!format!("{problems:?}").contains(key));
    }

    #[test]
    fn the_identity_is_the_caller_or_a_service_principal() {
        let caller = Uuid::new_v4();
        let sp = Uuid::new_v4();
        let own = PersonId::from_uuid(caller).to_string();
        let service = ServicePrincipalId::from_uuid(sp).to_string();
        assert_eq!(identity(&own, caller), Ok(caller));
        assert_eq!(identity(&service, caller), Ok(sp));
        assert!(identity(&PersonId::from_uuid(sp).to_string(), caller).is_err());
        assert!(identity("me", caller).is_err());
    }

    #[test]
    fn a_rollback_comes_alone_and_is_not_served_yet() {
        let problems = refused(read(
            request(json!({"rollback": {}})),
            Uuid::nil(),
            None,
            &kinds(),
        ));
        assert_eq!(fields(&problems), ["rollback"]);
        let problems = refused(read(
            request(json!({"rollback": {}, "bundle": V})),
            Uuid::nil(),
            None,
            &kinds(),
        ));
        assert_eq!(fields(&problems), ["rollback", "rollback"]);
    }

    #[test]
    fn a_per_person_plan_declares_only_its_own_names() {
        let doc = json!({"bundle": V, "isolate": "per-user", "resources": [
            {"address": "schema/w.sales_ann", "spec": {}},
            {"address": "schema/w.sales", "spec": {}},
        ]});
        let problems = refused(read(request(doc.clone()), Uuid::nil(), None, &kinds()));
        assert_eq!(fields(&problems), ["isolate"]);
        let problems = refused(read(request(doc), Uuid::nil(), Some("ann"), &kinds()));
        assert_eq!(fields(&problems), ["resources.schema/w.sales"]);
        let tables = [
            ResourceBody {
                address: "schema/w.s_ann".to_owned(),
                spec: json!({}),
            },
            ResourceBody {
                address: "table/w.s_ann.t".to_owned(),
                spec: json!({}),
            },
            ResourceBody {
                address: "table/w.shared.t".to_owned(),
                spec: json!({}),
            },
        ];
        let problems = own_names(&tables, "ann");
        assert_eq!(fields(&problems), ["resources.table/w.shared.t"]);
    }

    #[test]
    fn limits_and_odd_addresses() {
        let many: Vec<Value> = (0..=RESOURCES)
            .map(|i| json!({"address": format!("schema/s{i}"), "spec": {}}))
            .collect();
        let problems = refused(read(
            request(json!({"bundle": V, "resources": many})),
            Uuid::nil(),
            None,
            &kinds(),
        ));
        assert_eq!(fields(&problems), ["resources"]);
        let long = format!("schema/{}", "a".repeat(ADDRESS_BYTES));
        for bad in ["/a", "schema/", "schema/a\nb", long.as_str()] {
            assert_eq!(address_of(bad), None, "{bad:?}");
        }
        assert_eq!(address_of("table/w.s.t"), Some(("table", "w.s.t")));
        let value = "v".repeat(PARAM_BYTES + 1);
        let problems = refused(read(
            request(json!({"bundle": V, "params": {"big": value}})),
            Uuid::nil(),
            None,
            &kinds(),
        ));
        assert_eq!(fields(&problems), ["params.big"]);
        for action in [Action::Create, Action::Update, Action::Delete] {
            let back = match kind_action(action) {
                KindAction::Create => Action::Create,
                KindAction::Update => Action::Update,
                KindAction::Delete => Action::Delete,
            };
            assert_eq!(back, action);
        }
    }
}
