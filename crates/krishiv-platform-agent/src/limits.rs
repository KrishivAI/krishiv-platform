// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An agent's limits in one workspace, and the part of a compute's resource-group document that holds them.
//!
//! An agent's own number stands in the place of the workspace's default, which stands in the place of the platform's.
//! What a caller asks for can only lower the result. The compute's limits hold per compute; the two of the platform
//! MCP are counted by principal and workspace, not by session: a client may have none.

use krishiv_platform_types::ServicePrincipalId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The group every agent's own group is in.
pub const AGENTS_GROUP: &str = "agents";

/// The engine's two required counts where nothing limits them: the largest `system.resource_groups` can show.
const UNLIMITED: u64 = i32::MAX.unsigned_abs() as u64;

/// The largest count: what the engine's `system.resource_groups` can show.
pub const COUNT_MAX: u64 = UNLIMITED;

/// The most bytes or rows: the largest number a browser reads exactly.
pub const AMOUNT_MAX: u64 = (1 << 53) - 1;

/// The longest time, a year. The engine counts in milliseconds and refuses a whole document over one number it cannot.
pub const SECONDS_MAX: u64 = 365 * 24 * 60 * 60;

/// The period of a scan budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPeriod {
    /// An hour.
    Hour,
    /// A day.
    Day,
}

/// The limits of an agent, or a workspace's defaults. `None`: not set here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Queries at once on one compute.
    pub max_concurrent: Option<u64>,
    /// Queries that may wait on one compute.
    pub max_queued: Option<u64>,
    /// Memory of one query.
    pub per_query_memory_bytes: Option<u64>,
    /// Memory of the agent's queries together; past it new ones wait.
    pub agent_memory_bytes: Option<u64>,
    /// Bytes scanned in a period. Charged when a query ends, so it is a budget and no cap on one query.
    pub scan_budget_bytes: Option<u64>,
    /// The budget's period; set exactly when the budget is.
    pub scan_budget_period: Option<BudgetPeriod>,
    /// Bytes one query may scan.
    pub max_scan_bytes: Option<u64>,
    /// Seconds one query may run. The session cannot raise it.
    pub max_query_seconds: Option<u64>,
    /// Rows one query may return, over every protocol.
    pub max_result_rows: Option<u64>,
    /// Bytes one query may return, over every protocol.
    pub max_result_bytes: Option<u64>,
    /// Tool calls a minute.
    pub tool_calls_per_minute: Option<u64>,
    /// Tool calls at once.
    pub max_calls_at_once: Option<u64>,
}

/// Why limits are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LimitsError {
    /// A zero would refuse every query or call. (`max_queued` may be zero: nothing waits.)
    #[error("{0} is at least 1")]
    Zero(&'static str),
    /// Past the largest value. One number the engine cannot hold would make it refuse every agent's group.
    #[error("{0} is at most {1}")]
    TooLarge(&'static str, u64),
    /// One of the two was set alone.
    #[error("scan_budget_bytes and scan_budget_period are set together")]
    BudgetWithoutPeriod,
}

impl Limits {
    /// What holds for an agent when neither it nor its workspace says otherwise.
    pub const PLATFORM: Self = Self {
        max_concurrent: Some(4),
        max_queued: Some(4),
        per_query_memory_bytes: None,
        agent_memory_bytes: None,
        scan_budget_bytes: None,
        scan_budget_period: None,
        max_scan_bytes: None,
        max_query_seconds: Some(600),
        max_result_rows: None,
        max_result_bytes: None,
        tool_calls_per_minute: Some(60),
        max_calls_at_once: Some(2),
    };

    /// Checks one set of limits as a caller sends it.
    ///
    /// # Errors
    /// [`LimitsError`], naming the first field at fault.
    pub fn check(&self) -> Result<(), LimitsError> {
        for (name, value, min, max) in [
            ("max_concurrent", self.max_concurrent, 1, COUNT_MAX),
            ("max_queued", self.max_queued, 0, COUNT_MAX),
            (
                "per_query_memory_bytes",
                self.per_query_memory_bytes,
                1,
                AMOUNT_MAX,
            ),
            ("agent_memory_bytes", self.agent_memory_bytes, 1, AMOUNT_MAX),
            ("scan_budget_bytes", self.scan_budget_bytes, 1, AMOUNT_MAX),
            ("max_scan_bytes", self.max_scan_bytes, 1, AMOUNT_MAX),
            ("max_query_seconds", self.max_query_seconds, 1, SECONDS_MAX),
            ("max_result_rows", self.max_result_rows, 1, AMOUNT_MAX),
            ("max_result_bytes", self.max_result_bytes, 1, AMOUNT_MAX),
            (
                "tool_calls_per_minute",
                self.tool_calls_per_minute,
                1,
                COUNT_MAX,
            ),
            ("max_calls_at_once", self.max_calls_at_once, 1, COUNT_MAX),
        ] {
            in_range(name, value, min, max)?;
        }
        if self.scan_budget_bytes.is_some() != self.scan_budget_period.is_some() {
            return Err(LimitsError::BudgetWithoutPeriod);
        }
        Ok(())
    }

    /// These limits with `defaults` where they set nothing. The budget and its period go together.
    #[must_use]
    pub fn or(self, defaults: Self) -> Self {
        let (scan_budget_bytes, scan_budget_period) = if self.scan_budget_bytes.is_some() {
            (self.scan_budget_bytes, self.scan_budget_period)
        } else {
            (defaults.scan_budget_bytes, defaults.scan_budget_period)
        };
        Self {
            max_concurrent: self.max_concurrent.or(defaults.max_concurrent),
            max_queued: self.max_queued.or(defaults.max_queued),
            per_query_memory_bytes: self
                .per_query_memory_bytes
                .or(defaults.per_query_memory_bytes),
            agent_memory_bytes: self.agent_memory_bytes.or(defaults.agent_memory_bytes),
            scan_budget_bytes,
            scan_budget_period,
            max_scan_bytes: self.max_scan_bytes.or(defaults.max_scan_bytes),
            max_query_seconds: self.max_query_seconds.or(defaults.max_query_seconds),
            max_result_rows: self.max_result_rows.or(defaults.max_result_rows),
            max_result_bytes: self.max_result_bytes.or(defaults.max_result_bytes),
            tool_calls_per_minute: self
                .tool_calls_per_minute
                .or(defaults.tool_calls_per_minute),
            max_calls_at_once: self.max_calls_at_once.or(defaults.max_calls_at_once),
        }
    }
}

/// Checks that `value`, if set, is from `min` (0 or 1) to `max`.
pub(crate) fn in_range(
    name: &'static str,
    value: Option<u64>,
    min: u64,
    max: u64,
) -> Result<(), LimitsError> {
    match value {
        Some(v) if v < min => Err(LimitsError::Zero(name)),
        Some(v) if v > max => Err(LimitsError::TooLarge(name, max)),
        _ => Ok(()),
    }
}

/// `asked`, lowered to `limit`. The second value says whether the limit cut it.
#[must_use]
pub fn capped(asked: Option<u64>, limit: Option<u64>) -> (Option<u64>, bool) {
    match (asked, limit) {
        (Some(a), Some(l)) if a > l => (Some(l), true),
        (Some(a), _) => (Some(a), false),
        (None, l) => (l, false),
    }
}

/// What a compute's resource-group document gets for the agents of its workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentGroups {
    /// The group [`AGENTS_GROUP`], for the root group's `subGroups`.
    pub group: Value,
    /// One selector per agent. They go before every other selector: the first match decides.
    pub selectors: Vec<Value>,
}

/// The groups of `agents`, each with the limits in force for it ([`Limits::or`] already applied), under the root group
/// named `root`. `None` without agents.
///
/// `agents` is everyone who may still hold a compute token: the admitted agents, and those suspended, removed from the
/// workspace or deleted until their last token has ended. A query of one left out too early runs without limits.
///
/// Every agent has a group of its own, also one with no number of its own. An agent's id
/// looks like a service principal's, so no pattern selects "the other agents": one left out would run in the
/// compute's default group with no limit. Selected by the principal's id, which the platform sets on the session,
/// never by a name or a tag a client states.
#[must_use]
pub fn agent_groups(root: &str, agents: &[(ServicePrincipalId, Limits)]) -> Option<AgentGroups> {
    if agents.is_empty() {
        return None;
    }
    let selectors = agents
        .iter()
        .map(|(id, _)| {
            json!({"user": id.to_string(), "group": format!("{root}.{AGENTS_GROUP}.{id}")})
        })
        .collect();
    let groups: Vec<Value> = agents.iter().map(|(id, l)| group(*id, l)).collect();
    Some(AgentGroups {
        group: json!({
            "name": AGENTS_GROUP,
            "hardConcurrencyLimit": UNLIMITED,
            "maxQueued": UNLIMITED,
            "subGroups": groups,
        }),
        selectors,
    })
}

/// Why a compute's document cannot take the agents' groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DocumentError {
    /// It has no root group of the name, or is not such a document.
    #[error("the document has no such root group")]
    NoRoot,
    /// The root itself is where queries run. The engine refuses that for a group with subgroups.
    #[error("the default group and every selector must name a group below the root")]
    RootIsUsed,
    /// The name [`AGENTS_GROUP`] is taken.
    #[error("the root group already has a group for agents")]
    Taken,
}

/// `document` (a whole resource-group document) with the groups of `agents` below its root group `root` and their
/// selectors first. Whoever writes the document gives everybody else a leaf of their own below the root.
///
/// # Errors
/// [`DocumentError`]; the engine would refuse the result, and keep every old limit.
pub fn with_agents(
    mut document: Value,
    root: &str,
    agents: &[(ServicePrincipalId, Limits)],
) -> Result<Value, DocumentError> {
    let Some(groups) = agent_groups(root, agents) else {
        return Ok(document);
    };
    let root_is_used = document["defaultGroup"] == root
        || document["selectors"]
            .as_array()
            .is_some_and(|all| all.iter().any(|s| s["group"] == root));
    if root_is_used {
        return Err(DocumentError::RootIsUsed);
    }
    let found = document
        .get_mut("rootGroups")
        .and_then(Value::as_array_mut)
        .and_then(|roots| roots.iter_mut().find(|g| g["name"] == root))
        .and_then(Value::as_object_mut)
        .ok_or(DocumentError::NoRoot)?;
    let below = found
        .entry("subGroups")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or(DocumentError::NoRoot)?;
    if below.iter().any(|g| g["name"] == AGENTS_GROUP) {
        return Err(DocumentError::Taken);
    }
    below.push(groups.group);
    let mut selectors = groups.selectors;
    if let Some(Value::Array(others)) = document.get_mut("selectors").map(Value::take) {
        selectors.extend(others);
    }
    document["selectors"] = selectors.into();
    Ok(document)
}

fn group(id: ServicePrincipalId, limits: &Limits) -> Value {
    let mut group = Map::new();
    group.insert("name".into(), id.to_string().into());
    group.insert("workloadClass".into(), "agent".into());
    group.insert(
        "hardConcurrencyLimit".into(),
        limits.max_concurrent.unwrap_or(UNLIMITED).into(),
    );
    group.insert(
        "maxQueued".into(),
        limits.max_queued.unwrap_or(UNLIMITED).into(),
    );
    for (key, value) in [
        ("perQueryMemoryLimit", limits.per_query_memory_bytes),
        ("softMemoryLimit", limits.agent_memory_bytes),
        ("scanQuota", limits.scan_budget_bytes),
        ("perQueryScanLimit", limits.max_scan_bytes),
        ("perQueryResultRowsLimit", limits.max_result_rows),
        ("perQueryResultBytesLimit", limits.max_result_bytes),
    ] {
        if let Some(value) = value {
            group.insert(key.into(), value.into());
        }
    }
    if let (Some(_), Some(period)) = (limits.scan_budget_bytes, limits.scan_budget_period) {
        let period = match period {
            BudgetPeriod::Hour => "1h",
            BudgetPeriod::Day => "1d",
        };
        group.insert("scanQuotaPeriod".into(), period.into());
    }
    if let Some(seconds) = limits.max_query_seconds {
        group.insert(
            "perQueryExecutionTimeLimit".into(),
            format!("{seconds}s").into(),
        );
    }
    Value::Object(group)
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::PlatformId;

    use super::*;

    const FULL: Limits = Limits {
        max_concurrent: Some(2),
        max_queued: Some(0),
        per_query_memory_bytes: Some(1 << 30),
        agent_memory_bytes: Some(2 << 30),
        scan_budget_bytes: Some(1 << 40),
        scan_budget_period: Some(BudgetPeriod::Day),
        max_scan_bytes: Some(1 << 35),
        max_query_seconds: Some(90),
        max_result_rows: Some(10_000),
        max_result_bytes: Some(1 << 24),
        tool_calls_per_minute: Some(30),
        max_calls_at_once: Some(1),
    };

    fn id(n: u128) -> ServicePrincipalId {
        ServicePrincipalId::from_uuid(uuid::Uuid::from_u128(n))
    }

    #[test]
    fn an_agents_number_stands_before_the_default_even_when_it_is_higher() {
        let own = Limits {
            max_concurrent: Some(9),
            ..Limits::default()
        };
        let held = own.or(FULL).or(Limits::PLATFORM);
        assert_eq!(held.max_concurrent, Some(9));
        assert_eq!(held.tool_calls_per_minute, Some(30));
        assert_eq!(Limits::default().or(Limits::PLATFORM), Limits::PLATFORM);
    }

    #[test]
    fn a_budget_keeps_its_own_period() {
        let own = Limits {
            scan_budget_bytes: Some(5),
            scan_budget_period: Some(BudgetPeriod::Hour),
            ..Limits::default()
        };
        assert_eq!(own.or(FULL).scan_budget_period, Some(BudgetPeriod::Hour));
        assert_eq!(
            Limits::default().or(FULL).scan_budget_period,
            Some(BudgetPeriod::Day)
        );
    }

    #[test]
    fn a_zero_and_half_a_budget_are_refused() {
        assert_eq!(FULL.check(), Ok(()));
        assert_eq!(Limits::PLATFORM.check(), Ok(()));
        let zero = Limits {
            max_result_rows: Some(0),
            ..FULL
        };
        assert_eq!(zero.check(), Err(LimitsError::Zero("max_result_rows")));
        let half = Limits {
            scan_budget_period: None,
            ..FULL
        };
        assert_eq!(half.check(), Err(LimitsError::BudgetWithoutPeriod));
    }

    #[test]
    fn every_limit_has_an_upper_bound() {
        let all = |n| Limits {
            max_concurrent: Some(n),
            max_queued: Some(n),
            per_query_memory_bytes: Some(n),
            agent_memory_bytes: Some(n),
            scan_budget_bytes: Some(n),
            scan_budget_period: Some(BudgetPeriod::Day),
            max_scan_bytes: Some(n),
            max_query_seconds: Some(n),
            max_result_rows: Some(n),
            max_result_bytes: Some(n),
            tool_calls_per_minute: Some(n),
            max_calls_at_once: Some(n),
        };
        assert_eq!(all(SECONDS_MAX).check(), Ok(()));
        let Ok(Value::Object(fields)) = serde_json::to_value(all(u64::MAX)) else {
            unreachable!("a struct is an object")
        };
        for (name, value) in fields.iter().filter(|(_, v)| v.is_u64()) {
            let mut one = json!({ name: value });
            if name == "scan_budget_bytes" {
                one["scan_budget_period"] = "day".into();
            }
            let one = serde_json::from_value::<Limits>(one).unwrap_or_default();
            assert!(
                matches!(one.check(), Err(LimitsError::TooLarge(n, _)) if n == name),
                "{name}"
            );
        }
    }

    #[test]
    fn a_document_takes_the_agents_first_and_only_below_a_root_nobody_runs_in() {
        let document = |default: &str| {
            json!({
                "rootGroups": [{"name": "root", "hardConcurrencyLimit": 8, "maxQueued": 8, "subGroups": [
                    {"name": "everyone", "hardConcurrencyLimit": 8, "maxQueued": 8},
                ]}],
                "selectors": [{"queryType": "SELECT", "group": "root.everyone"}],
                "defaultGroup": default,
            })
        };
        let agents = [(id(1), FULL)];
        let with = with_agents(document("root.everyone"), "root", &agents).unwrap_or_default();
        assert_eq!(with["rootGroups"][0]["subGroups"][1]["name"], "agents");
        assert_eq!(with["selectors"][0]["user"], id(1).to_string());
        assert_eq!(with["selectors"][1]["group"], "root.everyone");
        assert_eq!(
            with_agents(document("root"), "root", &agents),
            Err(DocumentError::RootIsUsed)
        );
        assert_eq!(
            with_agents(document("root.everyone"), "other", &agents),
            Err(DocumentError::NoRoot)
        );
        assert_eq!(
            with_agents(with, "root", &agents),
            Err(DocumentError::Taken)
        );
        assert_eq!(
            with_agents(document("root"), "root", &[]),
            Ok(document("root"))
        );
    }

    #[test]
    fn a_caller_only_lowers() {
        assert_eq!(capped(Some(5), Some(10)), (Some(5), false));
        assert_eq!(capped(Some(50), Some(10)), (Some(10), true));
        assert_eq!(capped(None, Some(10)), (Some(10), false));
        assert_eq!(capped(Some(50), None), (Some(50), false));
    }

    #[test]
    fn every_limit_of_the_compute_is_in_the_agents_group() {
        let agent = id(1);
        let groups = agent_groups("root", &[(agent, FULL)]);
        let leaf = json!({
            "name": agent.to_string(),
            "workloadClass": "agent",
            "hardConcurrencyLimit": 2,
            "maxQueued": 0,
            "perQueryMemoryLimit": 1_073_741_824_u64,
            "softMemoryLimit": 2_147_483_648_u64,
            "scanQuota": 1_099_511_627_776_u64,
            "scanQuotaPeriod": "1d",
            "perQueryScanLimit": 34_359_738_368_u64,
            "perQueryExecutionTimeLimit": "90s",
            "perQueryResultRowsLimit": 10_000,
            "perQueryResultBytesLimit": 16_777_216,
        });
        assert_eq!(
            groups,
            Some(AgentGroups {
                group: json!({
                    "name": "agents",
                    "hardConcurrencyLimit": 2_147_483_647,
                    "maxQueued": 2_147_483_647,
                    "subGroups": [leaf],
                }),
                selectors: vec![
                    json!({"user": agent.to_string(), "group": format!("root.agents.{agent}")})
                ],
            })
        );
    }

    #[test]
    fn an_agent_without_numbers_still_has_a_group_and_a_selector() {
        let agents = [(id(1), FULL), (id(2), Limits::PLATFORM)];
        let groups = agent_groups("root", &agents).map(|g| {
            (
                g.group["subGroups"].as_array().map(Vec::len),
                g.selectors.len(),
            )
        });
        assert_eq!(groups, Some((Some(2), 2)));
        assert_eq!(agent_groups("root", &[]), None);
    }
}
