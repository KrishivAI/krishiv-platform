# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Krishiv AI
"""Models and operations, written by `cargo xtask sdks` from openapi.json. Do not edit."""

from __future__ import annotations

from typing import Any, Literal, NotRequired, Required, TypeAlias, TypedDict, Union


class AcceptInvitation(TypedDict):
    """`POST /api/v1/auth/invitations/{code}:accept`. Under `password_and_second_step` it sets the password; under
    `passkey_only` and `oidc_only` the body is `{}`."""

    password: NotRequired["Secret"]


class Accepted(TypedDict):
    """The answer of `:accept`: a sign-in state, or under `oidc_only` the provider's address (as `:begin`)."""

    authorization_url: NotRequired[str]
    state: NotRequired["SignInState"]


class AccessRequest(TypedDict):
    """A person's request for verbs on an object."""

    created_at: Required[str]
    decided_at: NotRequired[str]
    decided_by: NotRequired["PrincipalRef"]
    id: Required[str]
    message: Required[str]
    name: Required[str]
    object: Required[str]
    requester: Required["PrincipalRef"]
    state: Required["AccessRequestState"]
    verbs: Required[list[str]]
    version: Required[int]


class AccessRequestApprove(TypedDict):
    """The body of `POST /api/v1/w/{ws}/access-requests/{request}:approve`."""

    verbs: Required[list[str]]


class AccessRequestCreate(TypedDict):
    """The body of `POST /api/v1/w/{ws}/access-requests`."""

    message: NotRequired[str]
    object: Required[str]
    verbs: Required[list[str]]


class AccessRequestPage(TypedDict):
    """`GET /api/v1/w/{ws}/access-requests`: one page."""

    items: Required[list["AccessRequest"]]
    next_page_token: NotRequired["PageToken"]
    truncated: NotRequired[bool]


class AddedPerson(TypedDict):
    """The answer of an add: the person and the invitation's code."""

    invitation: Required["OneUseCode"]
    person: Required["Person"]


class AdmitAgent(TypedDict):
    """`POST /w/{ws}/agents`. The agent gets the role `viewer`, the only one an agent can hold."""

    agent: Required["ServicePrincipalId"]


class Agent(TypedDict):
    """An agent."""

    created_at: Required[str]
    id: Required["ServicePrincipalId"]
    name: Required[str]
    owner: Required["PrincipalRef"]
    purpose: Required[str]
    software: NotRequired[str]
    state: Required["AgentState"]
    suspended_as: NotRequired["Standing"]
    suspension_reason: NotRequired[str]
    tokens_end_at: NotRequired[str]
    version: Required[int]


class AgentCredential(TypedDict):
    """A credential, without its secret."""

    client_id: Required[str]
    created_at: Required[str]
    expires_at: Required[str]
    id: Required["AgentCredentialId"]
    last_used_at: NotRequired[str]


class AgentLimits(TypedDict):
    """`PUT /w/{ws}/agents/{agent}/limits`, the whole state, with `If-Match`."""

    allow_trigger_run: NotRequired[bool]
    default_compute: NotRequired[Union["ComputeId", None]]
    limits: Required[dict[str, Any]]


class AgentLimitsAnswer(TypedDict):
    """`GET /w/{ws}/agents/{agent}/limits`."""

    allow_trigger_run: Required[bool]
    default_compute: NotRequired[Union["ComputeId", None]]
    in_force: Required["Limits"]
    limits: Required["Limits"]
    pending_computes: Required[list["ComputeId"]]
    version: Required[int]


class AgentOwner(TypedDict):
    """The owner a request names: an agent owns nothing, so only a person or a team."""

    id: Required[str]
    kind: Required["AgentOwnerKind"]


class AgentSettings(TypedDict):
    """`PUT /w/{ws}/settings/agents`, the whole state, with `If-Match`."""

    approval_expiry_seconds: Required[int]
    default_mcp_compute: NotRequired[Union["ComputeId", None]]
    defaults: Required[dict[str, Any]]
    mcp_data_tools: Required[Literal["on", "metadata_only", "off"]]
    mcp_enabled: Required[bool]
    person_max_calls_at_once: NotRequired[Union[int, None]]
    person_tool_calls_per_minute: NotRequired[Union[int, None]]


class AgentSettingsAnswer(TypedDict):
    """`GET /w/{ws}/settings/agents`."""

    approval_expiry_seconds: Required[int]
    default_mcp_compute: NotRequired[Union["ComputeId", None]]
    defaults: Required["Limits"]
    mcp_data_tools: Required["McpDataTools"]
    mcp_enabled: Required[bool]
    person_max_calls_at_once: NotRequired[Union[int, None]]
    person_tool_calls_per_minute: NotRequired[Union[int, None]]
    version: Required[int]


class Alert(TypedDict):
    """An alert definition."""

    condition: Required["Condition"]
    destinations: NotRequired[list[str]]
    every_minutes: Required[int]
    for_seconds: NotRequired[int]
    on_no_data: NotRequired["OnNoData"]
    panel: NotRequired[Union["PanelRef", None]]
    parameters: NotRequired[dict[str, str]]
    saved_query: Required[str]
    title: Required[str]
    version: Required[int]


class AlertEvaluation(TypedDict):
    """One evaluation of an alert."""

    alert_version: Required[int]
    ended_at: Required[str]
    error_class: NotRequired[Union[str, None]]
    id: Required[str]
    observed: NotRequired[Union[float, None]]
    started_at: Required[str]
    state: Required[str]
    statement_id: NotRequired[Union[str, None]]


class AlertEventItem(TypedDict):
    """`GET /alert-events` item: one finding of an alert rule or of a table's freshness and volume rules."""

    figures: NotRequired[Union[dict[str, Any], None]]
    fired_at: Required[str]
    id: Required[int]
    kind: Required[str]
    resolved_at: NotRequired[Union[str, None]]
    rule_id: NotRequired[Union[str, None]]
    rule_name: NotRequired[Union[str, None]]
    subject_hidden: Required[bool]
    subject_id: NotRequired[Union[str, None]]
    subject_kind: Required[str]


class AlertObject(TypedDict):
    """An alert with its current document and state."""

    created_at: Required[str]
    created_by: Required["ObjectAuthor"]
    document: Required[dict[str, Any]]
    enabled: Required[bool]
    id: Required[str]
    last_evaluated_at: NotRequired[Union[str, None]]
    name: Required[str]
    privileges: Required[list["ObjectPrivilege"]]
    query_changed: Required[bool]
    run_as: Required["ObjectAuthor"]
    saved_query_version: Required[int]
    state: Required[str]
    state_since: Required[str]
    updated_at: Required[str]
    version: Required[int]


class AlertRule(TypedDict):
    """An alert rule as the API answers it."""

    created_by: Required[str]
    destinations: Required[list[dict[str, Any]]]
    enabled: Required[bool]
    for_seconds: Required[int]
    id: Required[str]
    kind: Required[str]
    last_fired_at: NotRequired[Union[str, None]]
    name: Required[str]
    params: Required[dict[str, Any]]
    params_hidden: NotRequired[list[str]]
    state: Required[str]
    version: Required[int]


class AlertRuleChange(TypedDict):
    """The body of a change; a field left out is kept. The kind cannot change."""

    destinations: NotRequired[Union[list[dict[str, Any]], None]]
    enabled: NotRequired[Union[bool, None]]
    for_seconds: NotRequired[Union[int, None]]
    name: NotRequired[Union[str, None]]
    params: NotRequired[Union[dict[str, Any], None]]


class Attempt(TypedDict):
    """One attempt in `GET /runs/{run}/tasks`."""

    attempt: Required[int]
    child_run_id: NotRequired[Union[str, None]]
    ended_at: NotRequired[Union[str, None]]
    error_class: NotRequired[Union[str, None]]
    id: Required[str]
    query_ids: Required[list[str]]
    repair_pass: Required[int]
    started_at: NotRequired[Union[str, None]]
    state: Required[str]
    task_key: Required[str]
    task_kind: Required[str]


class Attention(TypedDict):
    """Something that needs an admin's attention."""

    count: NotRequired[int]
    kind: Required["AttentionKind"]


class AuditActionInfo(TypedDict):
    """An audit action."""

    action: Required[str]
    audited_read: Required[bool]
    changes: Required[list["AuditFieldInfo"]]
    operations: Required[list[str]]
    resource: Required[str]
    verb: Required[str]


class AuditActions(TypedDict):
    """The body of `GET /api/v1/audit/actions`."""

    actions: Required[list["AuditActionInfo"]]


AuditChange = TypedDict(
    "AuditChange",
    {
        "field": "Required[str]",
        "from": "NotRequired[Union[str, None]]",
        "to": "NotRequired[Union[str, None]]",
    },
)


class AuditDigest(TypedDict):
    """One digest."""

    row_count: Required[int]
    sha256: Required[str]


class AuditDigestDay(TypedDict):
    """The digests of one day."""

    day: Required[str]
    organization: Required["AuditDigest"]
    previous_sha256: NotRequired[Union[str, None]]
    workspaces: Required[list["WorkspaceAuditDigest"]]


class AuditEntry(TypedDict):
    """One audit record."""

    action: Required[str]
    actor: NotRequired[Union["AuditParty", None]]
    at: Required[str]
    chain: NotRequired[Any]
    changes: Required[list["AuditChange"]]
    client: NotRequired[Union[str, None]]
    client_ip: NotRequired[Union[str, None]]
    compute_id: NotRequired[Union[str, None]]
    compute_name: NotRequired[Union[str, None]]
    details: Required[Any]
    id: Required[str]
    object: NotRequired[Union["AuditObject", None]]
    on_behalf_of: NotRequired[Union[str, None]]
    outcome: Required[str]
    principal: NotRequired[Union["AuditParty", None]]
    privilege: NotRequired[Union[str, None]]
    query_id: NotRequired[Union[str, None]]
    reason_class: NotRequired[Union[str, None]]
    repeat_count: NotRequired[Union[int, None]]
    source: Required[str]
    support_id: NotRequired[Union[str, None]]
    token_id: NotRequired[Union[str, None]]
    user_agent: NotRequired[Union[str, None]]


class AuditFieldInfo(TypedDict):
    """A field of an audit action's `changes`."""

    name: Required[str]
    secret: Required[bool]


class AuditObject(TypedDict):
    """What was acted on."""

    id: NotRequired[Union[str, None]]
    kind: Required[str]
    name: NotRequired[Union[str, None]]


class AuditParty(TypedDict):
    """Who acted, or for whom."""

    id: Required[str]
    kind: NotRequired[Union[str, None]]
    name: NotRequired[Union[str, None]]


class AutoBounds(TypedDict):
    """`auto`: the bounds of Auto's values. Also the schema of a create's and a patch's `auto`."""

    concurrency_max: NotRequired[Union[int, None]]
    concurrency_min: NotRequired[Union[int, None]]
    idle_timeout_max_s: NotRequired[Union[int, None]]
    idle_timeout_min_s: NotRequired[Union[int, None]]


AutoDecision = TypedDict(
    "AutoDecision",
    {
        "at": "Required[str]",
        "from": "Required[int]",
        "knob": "Required[str]",
        "reason": "Required[str]",
        "signals": "Required[dict[str, Any]]",
        "to": "Required[int]",
    },
)


class AutoDecisionList(TypedDict):
    """A page of decisions."""

    items: Required[list["AutoDecision"]]
    next_page_token: NotRequired[Union[str, None]]


class Backfill(TypedDict):
    """One backfill."""

    created_at: Required[str]
    end: Required[str]
    ended_at: NotRequired[str]
    id: Required[str]
    job_id: Required[str]
    max_concurrency: Required[int]
    operation_id: Required[str]
    runs: Required["BackfillRuns"]
    skip_succeeded: Required[bool]
    start: Required[str]
    started_at: NotRequired[str]
    state: Required[str]
    step: Required[str]
    succeeded_steps: Required[int]
    time_zone: Required[str]


class BackfillEstimate(TypedDict):
    """A guess at a backfill's duration."""

    basis_runs: Required[int]
    duration_seconds: Required[int]


class BackfillPlan(TypedDict):
    """What a dry run answers."""

    estimate: Required[Union["BackfillEstimate", None]]
    fire_match: Required[str]
    runs: Required[int]
    steps_total: Required[int]
    steps_without_fire: Required[Union[int, None]]
    succeeded_step_starts: Required[list[str]]
    succeeded_steps: Required[int]


class BackfillRuns(TypedDict):
    """The runs a backfill has made, by where they are."""

    cancelled: Required[int]
    failed: Required[int]
    queued: Required[int]
    running: Required[int]
    succeeded: Required[int]


class Backup(TypedDict):
    """One backup of the install."""

    finished_at: NotRequired[Union[str, None]]
    id: Required["BackupId"]
    platform_version: NotRequired[Union[str, None]]
    reason: NotRequired[Union["BackupReason", None]]
    requested_at: Required[str]
    size_bytes: NotRequired[Union[int, None]]
    started_at: NotRequired[Union[str, None]]
    state: Required["BackupState"]
    target: Required[str]
    trigger: Required["BackupTrigger"]
    verified_at: NotRequired[Union[str, None]]


class BackupSchedule(TypedDict):
    """When backups are taken, how many are kept and where they go."""

    cron: Required[str]
    enabled: Required[bool]
    keep: Required[int]
    next_at: NotRequired[Union[str, None]]
    target: Required[str]
    targets: Required[list["BackupTarget"]]
    timezone: Required[str]
    version: Required[int]


class BackupScheduleUpdate(TypedDict):
    """The new schedule, whole."""

    cron: Required[str]
    enabled: Required[bool]
    keep: Required[int]
    target: Required[str]
    timezone: Required[str]


class BackupTarget(TypedDict):
    """Where backups can go, by the name the host's settings give it."""

    name: Required[str]
    same_machine: Required[bool]


class BeaconBatch(TypedDict):
    """The console's events."""

    events: Required[list["BeaconEvent"]]


class BeaconEvent(TypedDict):
    """One event of the console."""

    event: Required[str]
    props: NotRequired[dict[str, str]]
    route: Required[str]


class BranchCreate(TypedDict):
    """`POST /branches` body."""

    expires_at: NotRequired[Union[str, None]]
    name: Required[str]
    scope: Required[Literal["workspace", "table"]]
    table: NotRequired[Union[str, None]]


class BranchItem(TypedDict):
    """`GET /branches` item: a copy-on-write view of the workspace's managed Iceberg tables, or of one table."""

    created_at: Required[str]
    created_by: Required[str]
    expires_at: Required[str]
    id: Required[str]
    name: Required[str]
    scope: Required["BranchScopeWord"]
    state: Required["BranchStateWord"]
    table_id: NotRequired[Union[str, None]]
    table_name: NotRequired[Union[str, None]]
    warehouse: Required[str]


class BudgetAlert(TypedDict):
    """An alert that a month has used up: it does not come again in that month, also when the spending falls."""

    at: Required[str]
    day: NotRequired[Union[str, None]]
    kind: Required["AlertKind"]
    month: Required[str]
    sent: Required[bool]
    threshold: NotRequired[Union[int, None]]


class BudgetBody(TypedDict):
    """A budget."""

    amount: Required[int]
    anomaly: Required[bool]
    created_at: Required[str]
    destination_ids: Required[list[str]]
    forecast: Required[bool]
    id: Required[str]
    include_jobs: Required[bool]
    name: Required[str]
    on_exceeded: Required["OnExceeded"]
    scope: Required["BudgetScope"]
    scope_name: NotRequired[Union[str, None]]
    scope_state: Required["ScopeState"]
    thresholds: Required[list[int]]
    unit: Required["BudgetUnit"]
    version: Required[int]


class BudgetCreate(TypedDict):
    """A budget to create."""

    amount: Required[int]
    anomaly: NotRequired[bool]
    destination_ids: NotRequired[list[str]]
    forecast: NotRequired[bool]
    include_jobs: NotRequired[bool]
    name: Required[str]
    on_exceeded: NotRequired[Literal["alert", "cancel_queries"]]
    scope: Required["BudgetScopeCreate"]
    thresholds: NotRequired[list[int]]
    unit: Required[Literal["core_hours", "cost"]]


class BudgetList(TypedDict):
    """A page of budgets."""

    items: Required[list["BudgetBody"]]
    next_page_token: NotRequired[Union[str, None]]


class BudgetPatch(TypedDict):
    """A change of a budget: the fields to set. An absent field stays as it is."""

    amount: NotRequired[int]
    anomaly: NotRequired[bool]
    destination_ids: NotRequired[list[str]]
    forecast: NotRequired[bool]
    include_jobs: NotRequired[bool]
    name: NotRequired[str]
    on_exceeded: NotRequired[Literal["alert", "cancel_queries"]]
    thresholds: NotRequired[list[int]]


class BudgetScopeCreate(TypedDict):
    """What a new budget counts: the kind and the fields of that kind, no others. A request has one closed object where an
    answer has [`BudgetScope`], whose kinds may grow."""

    id: NotRequired[str]
    key: NotRequired[str]
    kind: Required["BudgetScopeKind"]
    value: NotRequired[str]


class BudgetStatus(TypedDict):
    """Where a budget stands in the present month."""

    alerts: Required[list["BudgetAlert"]]
    budget_id: Required[str]
    cancelled: Required[int]
    cores_missing_sizes: Required[list[str]]
    cost_missing_sizes: Required[list[str]]
    currency: NotRequired[Union[str, None]]
    failed: Required[int]
    forecast: NotRequired[Union[int, None]]
    forecast_date: NotRequired[Union[str, None]]
    last_cancel_at: NotRequired[Union[str, None]]
    month: Required[str]
    no_progress: Required[list[str]]
    not_cancellable: Required[int]
    spent: NotRequired[Union[int, None]]
    spent_final: NotRequired[Union[int, None]]
    state: Required["BudgetState"]
    stopping_since: NotRequired[Union[str, None]]
    without_statement: Required[int]


class CancelBackfill(TypedDict):
    """What `POST /backfills/{backfill}:cancel` takes."""

    force: NotRequired[bool]


class CapabilityReport(TypedDict):
    """What the caller may do in a workspace."""

    closed: Required[list["ClosedPage"]]
    pages: Required[list[str]]
    verbs: Required[dict[str, list[str]]]


class CapturedColumn(TypedDict):
    """One column of a kept result."""

    name: Required[str]
    type: Required[str]


class CatalogColumn(TypedDict):
    """One column of [`ObjectItem::columns`]."""

    comment: NotRequired[Union[str, None]]
    field: NotRequired[str]
    masked: Required[bool]
    measure: NotRequired[bool]
    name: Required[str]
    nullable: Required[bool]
    type: Required[str]


class CatalogCreate(TypedDict):
    """`POST /catalogs` body: a new catalog of the workspace, a managed one unless `kind` says otherwise."""

    comment: NotRequired[Union[str, None]]
    connection: NotRequired[Union[str, None]]
    kind: NotRequired["NewCatalogKind"]
    name: Required[str]
    options: NotRequired[Union["ForeignOptions", None]]


class CatalogItem(TypedDict):
    """`GET /catalogs` item: a catalog the caller may `USE`."""

    comment: NotRequired[Union[str, None]]
    connection: NotRequired[Union[str, None]]
    created_at: Required[str]
    id: Required[str]
    kind: Required[str]
    name: Required[str]
    options: NotRequired[Union["ForeignOptions", None]]
    owner: Required[str]
    refreshed_at: NotRequired[Union[str, None]]
    version: Required[int]


class CatalogPatch(TypedDict):
    """`PATCH /catalogs/{cat}` body: a JSON merge patch; a field left out is unchanged. Takes `If-Match`."""

    comment: NotRequired[Union[str, None]]
    options: NotRequired["ForeignPatch"]


class CatalogRefresh(TypedDict):
    """`POST /catalogs/{cat}:refresh` answer."""

    generation: Required[int]
    refreshed: Required[bool]
    refreshed_at: Required[str]


class CauseCount(TypedDict):
    """How many failures had a cause."""

    cause: Required[str]
    count: Required[int]


class CdcScript(TypedDict):
    """The script."""

    script: Required[str]


class CdcScriptRequest(TypedDict):
    """What the script sets up."""

    new_role: NotRequired[Union[bool, None]]
    publication: NotRequired["PublicationOwner"]
    publication_name: Required[str]
    role: Required[str]
    service: NotRequired["SourceService"]
    tables: Required[list["CdcTable"]]


class CdcSlot(TypedDict):
    """A replication slot of a source that the platform keeps an eye on."""

    active: NotRequired[Union[bool, None]]
    checked_at: NotRequired[Union[str, None]]
    connection_id: Required[str]
    created_at: Required[str]
    id: Required[str]
    last_check_error: NotRequired[Union[str, None]]
    origin: Required[str]
    publication: NotRequired[Union[str, None]]
    retained_wal_bytes: NotRequired[Union[int, None]]
    safe_wal_size: NotRequired[Union[int, None]]
    slot_name: Required[str]
    state: Required[str]
    wal_bound: NotRequired[Union[int, None]]
    wal_rate: NotRequired[Union[int, None]]
    wal_status: NotRequired[Union[str, None]]


class CdcTable(TypedDict):
    """A table of the source, with each name exactly as the source stores it."""

    schema: Required[str]
    table: Required[str]


class Certification(TypedDict):
    """The certification of one object."""

    certified_at: Required[str]
    certified_by: Required["PrincipalRef"]
    changed_since: NotRequired[str]
    id: Required[str]
    name: NotRequired[str]
    note: Required[str]
    object: Required[str]
    replacement: NotRequired[str]
    status: Required["CertificationStatus"]


class CertificationBody(TypedDict):
    """The body of `PUT /api/v1/w/{ws}/objects/{type}/{id}/certification`."""

    note: Required[str]
    replacement: NotRequired[str]
    status: Required[Literal["certified", "deprecated"]]


class CertificationPage(TypedDict):
    """One page of `GET /api/v1/w/{ws}/certifications`: only the objects the caller sees."""

    items: Required[list["Certification"]]
    next_page_token: NotRequired["PageToken"]
    truncated: NotRequired[bool]


class ChainLink(TypedDict):
    """One link of a decision's chain: the grant, where it sits and how the principal holds it."""

    expires_at: NotRequired[str]
    held_by: Required[str]
    object: Required[str]
    role: NotRequired[str]
    tag: NotRequired[str]
    through: NotRequired[str]
    verb: Required[str]


class Change(TypedDict):
    """One change between two versions."""

    after: NotRequired[Any]
    before: NotRequired[Any]
    kind: Required["ChangeKind"]
    lines: NotRequired[list["DiffLine"]]
    path: Required[str]


class ChangeAgent(TypedDict):
    """`PATCH /org/agents/{agent}`, with `If-Match`."""

    purpose: NotRequired[str]
    software: NotRequired[str]


class ChangeResultShare(TypedDict):
    """What to change; a field left out stays as it is."""

    ends_at: NotRequired[str]
    people: NotRequired[list[str]]


class ChangedDataset(TypedDict):
    """A dataset that changed."""

    name: Required[str]


class CheckDefinition(TypedDict):
    """`POST /job-definitions/check`."""

    definition: Required[dict[str, Any]]


class CheckoutGitBranch(TypedDict):
    """A change of the copy's branch."""

    branch: Required[str]
    create: NotRequired[bool]


class ClientConsent(TypedDict):
    """What the consent page shows before the person answers."""

    client_name: Required[str]
    redirect_uri: Required[str]
    workspace_id: Required["WorkspaceId"]
    workspace_name: Required[str]


class ClientDecided(TypedDict):
    """Where the browser goes after the answer."""

    redirect_to: Required["Secret"]


class ClientDecision(TypedDict):
    """The person's answer on the consent page."""

    allow: Required[bool]
    request: Required["ClientRequest"]


class ClientRegistration(TypedDict):
    """`POST /api/v1/auth/clients`: an MCP client registers itself (RFC 7591 section 2). Client libraries send more than
    this reads (`scope`, `grant_types`, `logo_uri`); the RFC has a server ignore what it does not use."""

    client_name: Required[str]
    redirect_uris: Required[list[str]]


class ClientRequest(TypedDict):
    """An MCP client's request to sign a person in (RFC 6749 section 4.1.1, RFC 7636, RFC 8707): the query of
    `GET /api/v1/auth/authorize`, which the consent page passes on unchanged. A missing field is answered as the
    RFCs say, and a field not named here is ignored."""

    client_id: NotRequired[Union[str, None]]
    code_challenge: NotRequired[Union[str, None]]
    code_challenge_method: NotRequired[Union[str, None]]
    redirect_uri: NotRequired[Union[str, None]]
    resource: NotRequired[Union[str, None]]
    response_type: NotRequired[Union[str, None]]
    state: NotRequired[Union[str, None]]


class ClosedPage(TypedDict):
    """A console page that is closed to the caller."""

    page: Required[str]
    reason: Required["ClosedReason"]


class ColumnsOf(TypedDict):
    """Columns of one table."""

    columns: Required[list[str]]
    table: Required["TableId"]


class CommitGitCopy(TypedDict):
    """A commit of the copy's changed files."""

    message: Required[str]
    paths: NotRequired[list[str]]


class CommitItem(TypedDict):
    """`GET /tables/{id}/commits` item: one row of the table's `commit_log`, newest first."""

    committed_at: Required[str]
    committed_by: NotRequired[Union[str, None]]
    committed_by_work: NotRequired[Union[str, None]]
    id: Required[int]
    operation: NotRequired[Union[str, None]]
    restore_statement: NotRequired[Union[str, None]]
    snapshot_id: NotRequired[Union[str, None]]


class CompleteRequest(TypedDict):
    """`POST /volumes/{vol}/files:complete`. `Idempotency-Key` optional."""

    handle: Required["FileWriteHandleId"]
    parts: Required[list["CompletedPart"]]


class CompletedPart(TypedDict):
    """One stored part, as the store answered its `PUT`."""

    etag: Required[str]
    number: Required[int]


class Compute(TypedDict):
    """A compute (`GET /computes/{compute}`, each item of `GET /computes`)."""

    auto: Required["AutoBounds"]
    backend: Required[str]
    created_at: Required[str]
    effective: Required["Effective"]
    endpoints: NotRequired[Union["Endpoints", None]]
    endpoints_note: NotRequired[Union["EndpointsNote", None]]
    enforcement: Required["LimitEnforcement"]
    engine_fallback: NotRequired[Union[str, None]]
    engine_setting: Required[str]
    engine_version: NotRequired[Union[str, None]]
    floor_replace: NotRequired[Union["FloorReplace", None]]
    generation: Required[int]
    health_reason: NotRequired[Union[str, None]]
    id: Required[str]
    idle_stop_at: NotRequired[Union[str, None]]
    idle_timeout: NotRequired[Union[int, None]]
    kind: Required[str]
    last_failure: NotRequired[Union["LastFailure", None]]
    limits: Required["ComputeLimits"]
    mode: Required["ComputeMode"]
    name: Required[str]
    owner_principal: Required["ComputePrincipal"]
    pinned: Required[list["PinnedField"]]
    privileges: Required[list["Privilege"]]
    profile: Required[str]
    queued_queries: NotRequired[Union[int, None]]
    records_reason: NotRequired[Union[str, None]]
    running_queries: NotRequired[Union[int, None]]
    running_since: NotRequired[Union[str, None]]
    size: Required[str]
    spark_version: Required[str]
    start_refusal: NotRequired[Union[str, None]]
    start_waiting: NotRequired[Union["StartWaiting", None]]
    state: Required[str]
    statements: Required["StatementsCapability"]
    trust_stale: NotRequired[Union[bool, None]]
    trusts_install_root: NotRequired[Union[bool, None]]
    wake: NotRequired[Union[str, None]]
    workload: NotRequired[Union[str, None]]


class ComputeCapabilities(TypedDict):
    """The engine views of a compute."""

    views: Required[dict[str, "ComputeView"]]


class ComputeComplianceList(TypedDict):
    """The computes that break their owner's policy."""

    items: Required[list["ComputeNonCompliance"]]


class ComputeCreate(TypedDict):
    """The body of `POST /computes` (the console's `ComputeChange`, plus the registered fields)."""

    auto: NotRequired[Union["AutoBounds", None]]
    backend: NotRequired[Union[str, None]]
    engine_setting: NotRequired[Union[str, None]]
    flight_sql_url: NotRequired[Union[str, None]]
    idle_timeout: NotRequired[Union[int, None]]
    kind: NotRequired[Union[str, None]]
    limits: NotRequired[Union["ComputeLimits", None]]
    mode: NotRequired[Union[Literal["auto", "fixed"], None]]
    name: Required[str]
    profile: NotRequired[Union[str, None]]
    size: Required[str]
    trusts_install_root: NotRequired[Union[bool, None]]
    url: NotRequired[Union[str, None]]


class ComputeEvent(TypedDict):
    """One thing that happened to a compute."""

    actor: NotRequired[Union["ComputePrincipal", None]]
    at: Required[str]
    message: Required[str]
    reason: Required[str]
    seq: Required[int]


class ComputeEventList(TypedDict):
    """A page of events."""

    items: Required[list["ComputeEvent"]]
    next_page_token: NotRequired[Union[str, None]]


class ComputeLimits(TypedDict):
    """`limits`: `None` is no limit of the compute's own. Also the schema of a create's and a patch's
    `limits`, which [`crate::settings::Limits`] reads with unknown fields refused, so the schema says so too."""

    concurrency: NotRequired[Union[int, None]]
    max_queued: NotRequired[Union[int, None]]
    max_queued_time_s: NotRequired[Union[int, None]]
    memory_per_query_bytes: NotRequired[Union[int, None]]
    result_bytes: NotRequired[Union[int, None]]
    scan_bytes: NotRequired[Union[int, None]]
    time_limit_seconds: NotRequired[Union[int, None]]


class ComputeList(TypedDict):
    """`GET /computes`: a TA4.3 page."""

    items: Required[list["Compute"]]
    next_page_token: NotRequired[Union[str, None]]


class ComputeNonCompliance(TypedDict):
    """A compute that breaks its owner's policy."""

    compute_id: Required[str]
    name: Required[str]
    owner_principal: Required["ComputePrincipal"]
    violations: Required[list[str]]


class ComputePatch(TypedDict):
    """A `PATCH` body as the document writes it: a JSON merge patch (RFC 7396) of the editable fields. A field left
    out keeps its value; `null` removes `idle_timeout` (always on) and `flight_sql_url`, and `limits: null` removes
    every limit; `null` is refused for the others. `limits` entries are merged; `{}` changes nothing. Any other
    field is refused."""

    auto: NotRequired[Union["AutoBounds", None]]
    engine_setting: NotRequired[str]
    flight_sql_url: NotRequired[Union[str, None]]
    idle_timeout: NotRequired[Union[int, None]]
    limits: NotRequired[Union["ComputeLimits", None]]
    mode: NotRequired[Literal["auto", "fixed"]]
    pinned: NotRequired[list[Literal["idle_timeout", "concurrency"]]]
    profile: NotRequired[str]
    trusts_install_root: NotRequired[bool]
    url: NotRequired[str]


class ComputePolicy(TypedDict):
    """A compute policy."""

    id: Required[str]
    idle_max: NotRequired[Union[int, None]]
    idle_min: NotRequired[Union[int, None]]
    max_computes: NotRequired[Union[int, None]]
    max_size: NotRequired[Union[str, None]]
    never_allowed: Required[bool]
    profiles_allowed: NotRequired[Union[list[str], None]]
    sizes_allowed: NotRequired[Union[list[str], None]]
    subject: Required[str]
    version: Required[int]


class ComputePolicyCreate(TypedDict):
    """The body of `POST /compute-policies`."""

    idle_max: NotRequired[Union[int, None]]
    idle_min: NotRequired[Union[int, None]]
    max_computes: NotRequired[Union[int, None]]
    max_size: NotRequired[Union[str, None]]
    never_allowed: NotRequired[bool]
    profiles_allowed: NotRequired[Union[list[str], None]]
    sizes_allowed: NotRequired[Union[list[str], None]]
    subject: Required[str]


class ComputePolicyList(TypedDict):
    """A page of policies."""

    items: Required[list["ComputePolicy"]]
    next_page_token: NotRequired[Union[str, None]]


class ComputePolicyPatch(TypedDict):
    """The body of `PATCH /compute-policies/{policy}`: a merge patch. `null` removes a restriction."""

    idle_max: NotRequired[Union[int, None]]
    idle_min: NotRequired[Union[int, None]]
    max_computes: NotRequired[Union[int, None]]
    max_size: NotRequired[Union[str, None]]
    never_allowed: NotRequired[Union[bool, None]]
    profiles_allowed: NotRequired[Union[list[str], None]]
    sizes_allowed: NotRequired[Union[list[str], None]]


class ComputePrincipal(TypedDict):
    """A principal with its name (the console's `NamedPrincipal`)."""

    id: Required[str]
    kind: Required[str]
    name: Required[str]


class ComputeQuery(TypedDict):
    """A query running or queued on a compute."""

    id: Required[str]
    principal: Required["SessionPrincipal"]
    session_id: Required[str]
    started_at: NotRequired[Union[str, None]]
    state: Required[str]
    statement_class: NotRequired[Union[str, None]]
    submitted_at: NotRequired[Union[str, None]]
    text: NotRequired[Union[str, None]]


class ComputeQueryList(TypedDict):
    """A page of a compute's running and queued queries, the oldest first."""

    items: Required[list["ComputeQuery"]]
    next_page_token: NotRequired[Union[str, None]]


class ComputeResize(TypedDict):
    """The body of `:resize`."""

    size: Required[str]


class ComputeSession(TypedDict):
    """A session open on a compute's engine."""

    catalog: NotRequired[Union[str, None]]
    client: Required[str]
    client_detail: NotRequired[Union[str, None]]
    closable: Required[bool]
    id: Required[str]
    idle_since: NotRequired[Union[str, None]]
    job_run_id: NotRequired[Union[str, None]]
    opened_at: Required[str]
    principal: Required["SessionPrincipal"]
    running: Required[bool]


class ComputeSessionList(TypedDict):
    """A page of a compute's sessions, the oldest first."""

    items: Required[list["ComputeSession"]]
    next_page_token: NotRequired[Union[str, None]]


class ComputeSize(TypedDict):
    """One size."""

    available: Required[bool]
    cpu: Required[int]
    credits_per_hour: NotRequired[Union[int, None]]
    local_disk_bytes: Required[int]
    machines: Required[int]
    memory_bytes: Required[int]
    name: Required[str]


class ComputeSizeAdvice(TypedDict):
    """The advice on one compute."""

    advised_size: Required[str]
    compute_id: Required[str]
    compute_name: Required[str]
    concurrency_lowered_to: NotRequired[Union[int, None]]
    direction: Required["SizeDirection"]
    extra_cost: NotRequired[Union[int, None]]
    figures: Required["SizeFigures"]
    reason: Required["SizeReason"]
    running_seconds: Required[int]
    saving: NotRequired[Union[int, None]]
    size: Required[str]


class ComputeSizeList(TypedDict):
    """The install's sizes."""

    items: Required[list["ComputeSize"]]


class ComputeToken(TypedDict):
    """A compute token for the caller (X10)."""

    expires_at: Required[str]
    token: Required["Secret"]


class ComputeView(TypedDict):
    """Whether the compute's engine has one view."""

    available: Required[bool]
    since: NotRequired[Union[str, None]]


class ConditionAnyRows(TypedDict):
    """The query returned at least one row."""

    type: Required[Literal["any_rows"]]


class ConditionThreshold(TypedDict):
    """One number made of a column compares so with a threshold."""

    column: Required[str]
    operator: Required["Operator"]
    reduce: Required["Reduce"]
    threshold: Required[float]
    type: Required[Literal["threshold"]]


class Connection(TypedDict):
    """A connection."""

    created_at: Required[str]
    id: Required["ConnectionId"]
    kind: Required[str]
    name: Required[str]
    options: Required["ConnectionOptions"]
    owner: Required[str]
    secret_refs: Required[dict[str, Union[str, None]]]
    version: Required[int]


ConnectionOptions = TypedDict(
    "ConnectionOptions",
    {
        "database": "NotRequired[Union[str, None]]",
        "host": "NotRequired[Union[str, None]]",
        "port": "NotRequired[Union[int, None]]",
        "read.large_scan_hint": "NotRequired[Union[str, None]]",
        "read.max_estimated_rows": "NotRequired[Union[int, None]]",
        "read.max_sessions": "NotRequired[Union[int, None]]",
        "read.parallel_min_rows": "NotRequired[Union[int, None]]",
        "read.parallel_on_primary": "NotRequired[Union[bool, None]]",
        "read.read_only": "NotRequired[Union[bool, None]]",
        "read.replica_host": "NotRequired[Union[str, None]]",
        "read.statement_timeout_seconds": "NotRequired[Union[int, None]]",
        "tls": "NotRequired[Union[str, None]]",
        "user": "NotRequired[Union[str, None]]",
    },
)


class ConnectionSession(TypedDict):
    """Some sessions of a connection that are in use, or were a moment ago."""

    compute: NotRequired[Union[str, None]]
    granted_at: Required[str]
    id: Required[str]
    kind: Required[str]
    slots: Required[int]


class Connector(TypedDict):
    """A kind of connection."""

    kind: Required[str]
    manifest_version: Required[int]
    modes: Required[list[str]]


class ConnectorField(TypedDict):
    """One option of a kind."""

    choices: NotRequired[Union[list[str], None]]
    default: NotRequired[Any]
    fixed: Required[bool]
    max_length: NotRequired[Union[int, None]]
    maximum: NotRequired[Union[int, None]]
    minimum: NotRequired[Union[int, None]]
    moves_secrets: Required[bool]
    name: Required[str]
    required: Required[bool]
    type: Required["ConnectorFieldType"]


class ConnectorManifest(TypedDict):
    """What a connection of one kind takes."""

    checks: Required[list[str]]
    fields: Required[list["ConnectorField"]]
    kind: Required[str]
    manifest_version: Required[int]
    modes: Required[list[str]]
    secrets: Required[list["ConnectorSecret"]]


class ConnectorSecret(TypedDict):
    """A place for one secret of a kind."""

    name: Required[str]
    required: Required[bool]


class ContextItem(TypedDict):
    """One item of the workspace's context."""

    document: Required["ContextDocument"]
    id: Required["ContextItemId"]
    name: Required[str]
    published: Required[bool]
    source: Required[str]
    tables: Required[list["TableId"]]
    version: Required[int]


class CostTagKey(TypedDict):
    """One declared cost tag key."""

    description: NotRequired[str]
    key: Required[str]


class CostTagKeys(TypedDict):
    """The whole list of declared keys, as a `PUT` sends it."""

    keys: Required[list["CostTagKey"]]


class CostTags(TypedDict):
    """The organization's cost tag keys."""

    built_in: Required[list[str]]
    keys: Required[list["CostTagKey"]]
    version: Required[int]


class CoverageWeek(TypedDict):
    """One week's failures."""

    causes: Required[list["CauseCount"]]
    current: Required[bool]
    ends_at: Required[str]
    explained: Required[int]
    failures: Required[int]
    partly_kept: Required[bool]
    starts_at: Required[str]
    undiagnosed: Required[int]
    unexplained: Required[int]


class CreateAgent(TypedDict):
    """`POST /org/agents`."""

    name: Required[str]
    owner: Required["AgentOwner"]
    purpose: Required[str]
    software: NotRequired[str]


class CreateAlert(TypedDict):
    """`POST /alerts`."""

    document: Required["Alert"]
    name: Required[str]
    note: NotRequired[Union[str, None]]
    saved_query_version: Required[int]


class CreateConnection(TypedDict):
    """A new connection."""

    kind: Required[str]
    name: Required[str]
    options: Required["ConnectionOptions"]
    secret_refs: Required[dict[str, str]]


class CreateCredential(TypedDict):
    """`POST /org/agents/{agent}/credentials`."""

    expires_at: NotRequired[str]


class CreateDashboard(TypedDict):
    document: Required["Dashboard"]
    name: Required[str]
    note: NotRequired[Union[str, None]]


class CreateExternalLocation(TypedDict):
    """A new external location."""

    credential_id: Required["StorageCredentialId"]
    name: Required[str]
    read_only: NotRequired[bool]
    url: Required[str]


class CreateGitCopy(TypedDict):
    """A new copy of a repository."""

    branch: Required[str]
    folder: NotRequired[Union[str, None]]
    repo_url: Required[str]
    secret: Required[str]


class CreateJob(TypedDict):
    """`POST /jobs`."""

    cost_tags: NotRequired[dict[str, str]]
    definition: Required[dict[str, Any]]
    name: Required[str]
    owner_team_id: NotRequired[Union[str, None]]
    run_as: NotRequired[Union[str, None]]


class CreateNotebookSession(TypedDict):
    """Asks for the caller's session of a notebook."""

    compute: NotRequired[Union[str, None]]
    file_id: Required[str]


class CreatePipeline(TypedDict):
    """A pipeline to make."""

    description: NotRequired[str]
    files: NotRequired[Union[list["PipelineFile"], None]]
    name: Required[str]


class CreateReportToken(TypedDict):
    """The body of a create."""

    expires_at: NotRequired[Union[str, None]]


class CreateResultShare(TypedDict):
    """A result to share."""

    ends_at: NotRequired[str]
    people: Required[list[str]]
    statement_id: Required[str]
    title: Required[str]


class CreateSavedQuery(TypedDict):
    document: Required["SavedQuery"]
    name: Required[str]
    note: NotRequired[Union[str, None]]


class CreateStorageCredential(TypedDict):
    """A new storage credential."""

    cloud: Required[str]
    identity: Required["StorageIdentity"]
    name: Required[str]


class CreatedReportToken(TypedDict):
    """A token just made: its text is in this answer once, and never again."""

    secret: Required["Secret"]
    token: Required["ReportToken"]


class CreatedToken(TypedDict):
    """A token just made: the secret is in this answer once, and never again."""

    secret: Required["Secret"]
    token: Required["Token"]


class CreatedTrustRule(TypedDict):
    """A trust rule just made."""

    rule: Required["TrustRule"]
    warning: NotRequired[str]


class Webhook(TypedDict):
    """An endpoint as the API answers it."""

    created_at: Required[str]
    events: Required[list[str]]
    id: Required[str]
    name: Required[str]
    owner: Required[str]
    state: Required[str]
    state_reason: NotRequired[Union[str, None]]
    updated_at: Required[str]
    url: Required[str]
    version: Required[int]


class CreatedWebhook(Webhook):
    """The answer of a create: the endpoint and its signing secret, which no later answer carries."""

    signing_secret: Required[str]


class Credential(TypedDict):
    """A credential as the security page lists it: never its secret or its key."""

    created_at: Required[str]
    id: Required["CredentialId"]
    kind: Required["CredentialKind"]
    last_used_at: NotRequired[str]
    name: NotRequired[str]
    remaining: NotRequired[int]


class CredentialRename(TypedDict):
    """`POST /api/v1/me/credentials/{credential}:rename`."""

    name: Required[str]


class Credentials(TypedDict):
    """The caller's credentials."""

    items: Required[list["Credential"]]


class CredentialsAnswer(TypedDict):
    """A short-lived key of the object store. It works until `expires_at`, also when the caller's access is taken away
    before."""

    access_key_id: Required[str]
    bucket: Required[str]
    endpoint: Required[str]
    expires_at: Required[str]
    prefix: Required[str]
    region: Required[str]
    secret_access_key: Required[str]
    session_token: Required[str]


class CredentialsRequest(TypedDict):
    """`POST /volumes/{vol}:credentials`."""

    mode: Required["CredentialsMode"]
    prefix: NotRequired[str]


class Dashboard(TypedDict):
    """A dashboard definition."""

    compute: NotRequired[Union[str, None]]
    panels: NotRequired[list["Panel"]]
    refresh: NotRequired["Refresh"]
    time_range: NotRequired[Union[str, None]]
    title: Required[str]
    variables: NotRequired[list["Variable"]]
    version: Required[int]


class DashboardObject(TypedDict):
    created_at: Required[str]
    created_by: Required["ObjectAuthor"]
    document: Required[dict[str, Any]]
    id: Required[str]
    name: Required[str]
    privileges: Required[list["ObjectPrivilege"]]
    updated_at: Required[str]
    version: Required[int]


class DashboardRun(TypedDict):
    """The answer of a run: what each panel reads its rows from."""

    panels: Required[list["PanelRun"]]
    version: Required[int]


class DashboardVersion(TypedDict):
    author: Required["ObjectAuthor"]
    document: Required[dict[str, Any]]
    id: Required[str]
    note: NotRequired[Union[str, None]]
    number: Required[int]
    saved_at: Required[str]


class DatasetPipeline(TypedDict):
    """A pipeline as a dataset names it."""

    id: Required[str]
    name: Required[str]


class DatasetRefresh(TypedDict):
    """What a run did with one dataset."""

    committed_at: NotRequired[str]
    error_class: NotRequired[str]
    method: NotRequired[str]
    name: Required[str]
    reason: NotRequired[str]
    state: Required[str]


class DatasetRefreshEntry(TypedDict):
    """What one run did with the dataset."""

    committed_at: NotRequired[str]
    ended_at: NotRequired[str]
    error_class: NotRequired[str]
    id: Required[str]
    method: NotRequired[str]
    queued_at: Required[str]
    reason: NotRequired[str]
    started_at: NotRequired[str]
    state: Required[str]


class DatasetState(TypedDict):
    """How a materialized view or a streaming table stands, as the platform last saw it."""

    filled: Required[bool]
    full_name: Required[str]
    kind: Required[str]
    last_method: NotRequired[str]
    last_refresh_at: NotRequired[str]
    pipeline: NotRequired["DatasetPipeline"]
    refreshing: Required[bool]
    seen_at: NotRequired[str]
    state: Required[str]


class DatasetUsage(TypedDict):
    """The use of a dataset over the last days."""

    days: Required[int]
    usage: Required[list["DatasetUsageDay"]]


class DatasetUsageDay(TypedDict):
    """One day of use. A day without an entry is one the platform knows nothing of."""

    day: Required[str]
    last_read_at: NotRequired[str]
    reads: NotRequired[int]
    refresh_compute_ms: NotRequired[int]


class Deactivate(TypedDict):
    """`POST /api/v1/org/people/{person}:deactivate`; the body is optional (no `Content-Type` and no content: no
    `reassign_to`)."""

    reassign_to: NotRequired[str]


class DefinitionProblems(TypedDict):
    """The answer of [`CHECK_JOB_DEFINITION`]."""

    problems: Required[list["FieldProblem"]]


class DeleteAnswer(TypedDict):
    """The answer to `DELETE /volumes/{vol}/files/{path}?if_version=`: the file id and the new token, which
    an undelete (`:restore` with `file_id`) names."""

    file_id: Required["FileId"]
    version: Required[str]


class DeletedFile(TypedDict):
    """A deleted file of the path: what an undelete (`:restore` with `file_id`) names."""

    deleted_at: Required[str]
    file_id: Required["FileId"]
    more_versions: Required[bool]
    version: Required[str]
    versions: Required[list["FileVersionEntry"]]


class DeployPipeline(TypedDict):
    """What to deploy, and what happens to the data of the datasets that changed."""

    accept_diverged: NotRequired[bool]
    decisions: NotRequired[dict[str, Literal["keep", "full_refresh"]]]
    fingerprint: NotRequired[Union[str, None]]
    reason: NotRequired[Union[str, None]]


class DeployRequest(TypedDict):
    """The body of [`DEPLOY`]."""

    plan: Required[str]


class Deprecated(TypedDict):
    """A deprecated operation."""

    deprecated_since: Required[str]
    method: Required[str]
    path: Required[str]
    preview: Required[bool]
    sunset_at: NotRequired[str]


class DeviceCode(TypedDict):
    """A device code and the code the person types (RFC 8628 section 3.2)."""

    device_code: Required["Secret"]
    expires_in: Required[int]
    interval: Required[int]
    user_code: Required["Secret"]
    verification_uri: Required[str]
    verification_uri_complete: Required["Secret"]


class DeviceRequest(TypedDict):
    """A device's request, as the device page shows it before the person approves."""

    address: Required[str]
    client_name: Required[str]
    expires_at: Required[str]
    requested_at: Required[str]


class DeviceStart(TypedDict):
    """`POST /api/v1/auth/device`: the CLI asks for a device code (RFC 8628 section 3.1)."""

    client_name: Required[str]


class DiffLine(TypedDict):
    """One line of a text's diff. Lines far from a change are left out: the numbers show the gap."""

    after: NotRequired[Union[int, None]]
    before: NotRequired[Union[int, None]]
    kind: Required["LineKind"]
    text: Required[str]


class DiscardGitChanges(TypedDict):
    """The changed files to bring back to the last commit."""

    paths: Required[list[str]]


class DropAnswer(TypedDict):
    """`DELETE /{catalogs|schemas|objects}/{id}` answer: what was dropped."""

    full_name: Required[str]
    id: Required[str]
    in_trash: Required[bool]
    kind: Required["SecurableKind"]


class DroppedList(TypedDict):
    """`GET /dropped` answer: a TA4.3 page, newest drop first, and the workspace's period."""

    items: Required[list["DroppedObject"]]
    next_page_token: NotRequired[Union[str, None]]
    retention_days: Required[int]


class DroppedObject(TypedDict):
    """`GET /dropped` item: one soft-deleted securable, as the console's "Recently deleted" and the engine's
    `SHOW ... DROPPED` show it. Shown to its owner, a workspace admin, and whoever dropped it while they still hold
    the right they dropped it with; to anyone else it is absent here and `404` on `:undrop` and `:purge`."""

    children: Required[int]
    dropped_at: Required[str]
    dropped_by: NotRequired[Union[str, None]]
    dropped_by_name: NotRequired[Union[str, None]]
    grants: Required[int]
    id: Required[str]
    kind: Required["SecurableKind"]
    name: Required[str]
    name_taken: Required[bool]
    parent_dropped: Required[bool]
    parent_id: NotRequired[Union[str, None]]
    purge_after: Required[str]
    purge_bytes: Required[int]
    purge_rows: Required[int]
    within: NotRequired[Union[str, None]]


class Effective(TypedDict):
    """`effective`: the value that a person set, or else Auto's within its bounds, or else the default."""

    concurrency: NotRequired[Union[int, None]]
    idle_timeout: NotRequired[Union[int, None]]


class EmailResult(TypedDict):
    """The result of an email; it holds nothing the mail server said but its number."""

    outcome: Required["EmailOutcome"]
    reason: NotRequired["EmailReason"]
    smtp_code: NotRequired[int]


class Endpoints(TypedDict):
    """`endpoints`: where a client connects."""

    flight_sql: NotRequired[Union[str, None]]
    port: NotRequired[Union[int, None]]
    spark_connect: NotRequired[Union[str, None]]
    statements: NotRequired[Union[str, None]]
    tls_root: NotRequired[Union["TlsRoot", None]]


class Enrolled(TypedDict):
    """A second step enrolled. A restricted session becomes full (a new cookie); the first enrolment also answers the
    ten recovery codes, once."""

    credential: Required["Credential"]
    recovery_codes: Required[list["Secret"]]


ErrorBody = TypedDict(
    "ErrorBody",
    {
        "chain": "NotRequired[Any]",
        "class": "NotRequired[str]",
        "code": "Required[\"ErrorCode\"]",
        "details": "NotRequired[\"ErrorDetails\"]",
        "hint": "NotRequired[str]",
        "message": "Required[str]",
        "sqlstate": "NotRequired[str]",
        "support_id": "Required[\"SupportId\"]",
    },
)


class ErrorEnvelope(TypedDict):
    """The body of an error answer, `{"error": {...}}`."""

    error: Required["ErrorBody"]


class ExplainRequest(TypedDict):
    """`POST /api/v1/w/{ws}/access:explain`."""

    object: Required[str]
    principal: NotRequired[str]
    verb: Required[str]


class Explanation(TypedDict):
    """The answer of `access:explain`."""

    allowed: Required[bool]
    chain: Required[list["ChainLink"]]
    state: NotRequired[str]


class ExternalLocation(TypedDict):
    """An external location."""

    created_at: Required[str]
    credential_id: NotRequired[Union["StorageCredentialId", None]]
    id: Required["ExternalLocationId"]
    name: Required[str]
    owner: Required[str]
    read_only: Required[bool]
    url: Required[str]
    version: Required[int]


class FailureCount(TypedDict):
    """An error class and how many failed queries had it."""

    count: Required[int]
    error_class: Required[str]


class FieldProblem(TypedDict):
    """One problem with one request field, for `invalid_request`."""

    field: Required[str]
    problem: Required[str]


class Figures(TypedDict):
    """The figures of a group or of the range."""

    bytes_scanned: Required[int]
    compute_hours: NotRequired[Union[float, None]]
    core_hours: NotRequired[Union[float, None]]
    cost: NotRequired[Union[int, None]]
    cpu_ns: Required[int]
    queries: Required[int]
    wall_ns: Required[int]


class FileEntry(TypedDict):
    """A file as a list or a completed upload shows it."""

    file_id: Required["FileId"]
    modified_at: Required[str]
    modified_by: NotRequired["PrincipalRef"]
    path: Required[str]
    size: Required[int]
    version: Required[str]


class FileList(TypedDict):
    """`GET /volumes/{vol}/files?prefix=&delimiter=&page_token=&page_size=`: cursor-paged by path (TA4.3); `.staging/`
    and `.versions/` never shown. Without `delimiter` every file under the prefix, flat. With `delimiter=/` (the only
    one) one level: the files directly under the prefix and its `folders`, which page together in one byte order, so
    `page_size` counts both."""

    files: Required[list["FileEntry"]]
    folders: NotRequired[list[str]]
    next_page_token: NotRequired["PageToken"]


class FileRead(TypedDict):
    """The answer to `GET /volumes/{vol}/files/{path}` (`{path}` is one percent-encoded segment): the file, and
    where its bytes are. No content passes through this API."""

    file: Required["FileEntry"]
    url: Required[str]


class FileVersionEntry(TypedDict):
    """A version of a file whose bytes are still held."""

    committed_at: Required[str]
    current: Required[bool]
    kind: Required["VersionKind"]
    size: NotRequired[int]
    version: Required[str]
    written_by: NotRequired["PrincipalRef"]


class FileVersionList(TypedDict):
    """The answer to `GET /volumes/{vol}/files/{path}/versions`: the versions of the file at the path or, with
    `deleted=true`, the files deleted there. `page_size` counts the one it lists."""

    deleted: NotRequired[list["DeletedFile"]]
    next_page_token: NotRequired["PageToken"]
    versions: Required[list["FileVersionEntry"]]


class FireTime(TypedDict):
    """When a schedule fires once."""

    asked_local_time: NotRequired[str]
    dst: Required[str]
    fire_time: Required[str]
    local_time: Required[str]


class FiresPage(TypedDict):
    """One page of `GET /jobs/fires`."""

    from_used: Required[str]
    items: Required[list["JobFire"]]
    next_page_token: NotRequired["PageToken"]


class FiresPreview(TypedDict):
    """The answer of `GET /jobs/fires/preview`."""

    items: Required[list["FireTime"]]


class FirstStep(TypedDict):
    """One first step."""

    at: NotRequired[Union[str, None]]
    step: Required[str]


class FirstSteps(TypedDict):
    """The first-steps progress ("first steps 1 of 3")."""

    done: Required[int]
    steps: Required[list["FirstStep"]]
    total: Required[int]


class FlagList(TypedDict):
    """The organization's flags, by key."""

    items: Required[list["FlagView"]]


class FlagRule(TypedDict):
    """A value given to the organization or to a workspace."""

    expires_at: NotRequired[Union[str, None]]
    scope: Required[str]
    scope_id: Required[str]
    value: Required["FlagValue"]


class FlagUpdate(TypedDict):
    """The body of a change; a field left out is kept, and `null` takes the organization's own back."""

    default: NotRequired[Union["FlagValue", None]]
    description: NotRequired[Union[str, None]]
    state: NotRequired[Union[str, None]]


class FlagView(TypedDict):
    """A flag, with what the organization changed about it."""

    client_visible: Required[bool]
    declared: Required[bool]
    declared_default: NotRequired[Union["FlagValue", None]]
    default: NotRequired[Union["FlagValue", None]]
    description: NotRequired[Union[str, None]]
    key: Required[str]
    rules: Required[list["FlagRule"]]
    state: Required[str]
    variants: NotRequired[Union[list[str], None]]
    version: Required[int]


class FloorReplace(TypedDict):
    """`floor_replace`: the below-floor replace's bound."""

    engine_setting: Required[str]
    last_failure: NotRequired[Union[str, None]]


class ForeignColumn(TypedDict):
    """One column of a [`ForeignTableDetail`]."""

    comment: NotRequired[Union[str, None]]
    key_position: NotRequired[Union[int, None]]
    name: Required[str]
    nullable: Required[bool]
    type: Required[str]


class ForeignOptions(TypedDict):
    """What a foreign catalog shows and how it reads, as `POST /catalogs` takes it, the catalog's row stores it and the
    answers show it."""

    database: Required[str]
    schemas: NotRequired[Union[list[str], None]]
    settings: NotRequired[dict[str, str]]


class ForeignPatch(TypedDict):
    """A change of a foreign catalog's options. Its database and its connection never change."""

    schemas: NotRequired[Union[list[str], None]]
    settings: NotRequired[dict[str, Union[str, None]]]


class ForeignTable(TypedDict):
    """One table or view of a foreign catalog, as its database has it now."""

    comment: NotRequired[Union[str, None]]
    estimated_rows: NotRequired[Union[int, None]]
    has_primary_key: Required[bool]
    id: Required[str]
    kind: Required["ListedKind"]
    name: Required[str]


class ForeignTableDetail(TypedDict):
    """`GET /catalogs/{cat}/schemas/{sch}/tables/{tbl}` answer."""

    columns: NotRequired[list["ForeignColumn"]]
    comment: NotRequired[Union[str, None]]
    estimated_rows: NotRequired[Union[int, None]]
    has_primary_key: Required[bool]
    id: Required[str]
    kind: Required["ListedKind"]
    name: Required[str]


class ForeignTableList(TypedDict):
    """`GET /catalogs/{cat}/schemas/{sch}/tables` answer: tables of one schema of a foreign catalog, by name."""

    items: Required[list["ForeignTable"]]
    next_page_token: NotRequired["PageToken"]
    truncated: Required[bool]


class GitChange(TypedDict):
    """A file that differs from the last commit."""

    change: Required[str]
    path: Required[str]


class GitConflict(TypedDict):
    """A file that the caller and the remote both changed."""

    mine: Required["GitSide"]
    path: Required[str]
    state: Required[str]
    theirs: Required["GitSide"]


class GitCopy(TypedDict):
    """A person's copy of a repository."""

    ahead: NotRequired[Union[int, None]]
    behind: NotRequired[Union[int, None]]
    branch: Required[str]
    changes: Required[list["GitChange"]]
    changes_total: Required[int]
    conflicts: Required[list["GitConflict"]]
    folder: Required[str]
    head: NotRequired[Union[str, None]]
    id: Required[str]
    merging: Required[bool]
    operation: NotRequired[Union["GitOperation", None]]
    repo_url: Required[str]
    secret: NotRequired[Union["GitSecret", None]]
    status_at: NotRequired[Union[str, None]]


class GitCopyList(TypedDict):
    """The caller's copies."""

    copies: Required[list["GitCopy"]]


class GitOperation(TypedDict):
    """One operation on a copy. A copy runs one at a time."""

    ended_at: NotRequired[Union[str, None]]
    error: NotRequired[Union["GitOperationError", None]]
    id: Required[str]
    kind: Required[str]
    started_at: Required[str]
    state: Required[str]


class GitOperationError(TypedDict):
    """Why an operation failed."""

    code: Required[str]
    message: Required[str]
    paths: NotRequired[list[str]]
    recovered: NotRequired[list["RecoveredGitFile"]]


class GitSecret(TypedDict):
    """The secret a copy signs in with."""

    id: Required[str]
    name: Required[str]


class GitSide(TypedDict):
    """One side of a conflict: either `absent`, or the other three fields."""

    absent: NotRequired[Union[bool, None]]
    hash: NotRequired[Union[str, None]]
    relay_path: NotRequired[Union[str, None]]
    size: NotRequired[Union[int, None]]


class Grant(TypedDict):
    """One row of an object's grants."""

    expires_at: NotRequired[str]
    grantee: Required["PrincipalRef"]
    kind: Required[str]
    source: Required["GrantSource"]
    verb: Required[str]


class GrantChange(TypedDict):
    """The body of `POST` (adds) and `DELETE` (removes) of `…/grants`. An add that exists and a remove that does
    not are no change (an add that asks for another end than the grant has changes it); a call that changes nothing
    writes nothing."""

    expires_at: NotRequired[Union[str, None]]
    grantee: Required[str]
    kind: NotRequired[str]
    object: Required[str]
    verbs: Required[list[str]]


class GrantWarning(TypedDict):
    """A warning about one grantee's rows; a caller without `MANAGE` gets only those about its own."""

    code: Required["GrantWarningCode"]
    grantee: Required["PrincipalRef"]


class GraphDataset(TypedDict):
    """One dataset of a graph."""

    kind: Required["DatasetKind"]
    name: Required[str]
    reads: Required[list["GraphRead"]]


class GraphRead(TypedDict):
    """Something that a dataset reads."""

    dataset: Required[bool]
    name: Required[str]


class GridPos(TypedDict):
    """A panel's place on the grid, in grid columns and rows."""

    h: Required[int]
    w: Required[int]
    x: Required[int]
    y: Required[int]


class Group(Figures):
    """One group: a key is null when the answer is not grouped by it or the group has none; `kind` says why."""

    agent: NotRequired[Union[str, None]]
    agent_name: NotRequired[Union[str, None]]
    compute: NotRequired[Union[str, None]]
    compute_name: NotRequired[Union[str, None]]
    day: NotRequired[Union[str, None]]
    job: NotRequired[Union[str, None]]
    kind: Required["Kind"]
    person: NotRequired[Union[str, None]]
    person_kind: NotRequired[Union[str, None]]
    person_name: NotRequired[Union[str, None]]
    tag: NotRequired[Union[str, None]]
    team: NotRequired[Union[str, None]]
    team_name: NotRequired[Union[str, None]]


class HandleRequest(TypedDict):
    """`POST /volumes/{vol}/files:abort`. `Idempotency-Key` optional."""

    handle: Required["FileWriteHandleId"]


class HealthBody(TypedDict):
    """The answer of `GET /api/v1/w/{ws}/health`."""

    checked_at: Required[str]
    parts: Required[list["PartReport"]]
    state: Required["HealthState"]


class HealthCheck(TypedDict):
    """One check of a [`TableHealth`]."""

    cause: NotRequired[Union["HealthUnknown", None]]
    check: Required["HealthCheckKind"]
    level: Required["HealthLevel"]


class HomeBody(TypedDict):
    """The answer of `GET /api/v1/w/{ws}/home`."""

    compute: NotRequired[Union["HomeCompute", None]]
    failed_runs: Required[list["RecentItem"]]
    first_steps: Required["FirstSteps"]
    recent: Required[list["RecentItem"]]
    workspace_id: Required[str]


class HomeCompute(TypedDict):
    """The `default` compute's summary."""

    idle_timeout_seconds: NotRequired[Union[int, None]]
    name: Required[str]
    size: Required[str]
    state: Required[str]


class Invitation(TypedDict):
    """An invitation or a reset code, as its page shows it."""

    email: Required[str]
    expires_at: Required[str]
    inviter: Required[str]
    keeps_password: NotRequired[bool]
    methods: Required["SignInMethods"]
    organization: Required[str]
    purpose: NotRequired["InvitationPurpose"]
    workspaces: NotRequired[list["InvitedWorkspace"]]


class InvitedWorkspace(TypedDict):
    """A workspace an invitation adds the person to."""

    name: Required[str]
    role: Required[str]


class IssuedToken(TypedDict):
    """The CLI's token."""

    access_token: Required["Secret"]
    expires_in: Required[int]
    issued_token_type: NotRequired[str]
    scope: NotRequired[str]
    token_type: Required[str]


class Job(TypedDict):
    """A job as the API answers it."""

    cost_tags: Required[dict[str, str]]
    created_at: Required[str]
    current_version: Required[int]
    definition: Required[dict[str, Any]]
    id: Required[str]
    last_ended_run: NotRequired[Union["RunBrief", None]]
    managed_by: Required[str]
    name: Required[str]
    next_run_at: NotRequired[Union[str, None]]
    owner: Required["JobPrincipal"]
    owner_team: NotRequired["JobTeam"]
    paused: Required[bool]
    recent_runs: Required[list["RunBrief"]]
    run_as: Required["JobPrincipal"]
    updated_at: Required[str]
    version: Required[int]


class JobAttribution(TypedDict):
    """Which work has its job on its time."""

    task_kinds: Required[list[str]]


class JobFire(FireTime):
    """One coming fire of a job's trigger."""

    job_id: Required[str]
    job_name: Required[str]
    overlap_policy: Required[str]
    paused: Required[bool]
    time_zone: Required[str]
    trigger_id: Required[str]


class JobPrincipal(TypedDict):
    """A principal as a job names it."""

    id: Required[str]
    kind: Required[str]
    name: NotRequired[str]


class JobTeam(TypedDict):
    """The team a job's cost belongs to."""

    id: Required[str]
    name: Required[str]


class JobVersion(TypedDict):
    """One version in `GET /jobs/{job}/versions`, newest first."""

    created_at: Required[str]
    created_by: Required["JobPrincipal"]
    definition: Required[dict[str, Any]]
    id: Required[str]
    number: Required[int]
    source: Required[str]


class Kernel(TypedDict):
    """A kernel of a session."""

    id: Required[str]
    kernel_no: Required[int]
    language: Required[str]
    outputs_lost: NotRequired[Union[bool, None]]
    reason: NotRequired[Union["KernelStopped", None]]
    since: Required[str]
    stage: NotRequired[Union["KernelStage", None]]
    state: Required["KernelState"]
    stop_reason: NotRequired[Union["KernelStopReason", None]]
    stops_at: NotRequired[Union[str, None]]


class KernelList(TypedDict):
    """The kernels that run in the workspace."""

    kernels: Required[list["ListedKernel"]]


class KeySet(TypedDict):
    """The `platform` key set: a JWKS (RFC 7517 section 5)."""

    keys: Required[list[Any]]


class LastFailure(TypedDict):
    """`last_failure`: the newest member's end, as the compute's event says it."""

    at: Required[str]
    message: NotRequired[Union[str, None]]
    reason: Required[str]


class LimitEnforcement(TypedDict):
    """`enforcement`: one entry per limit, null where the limit is not set."""

    concurrency: NotRequired[Union["Enforcement", None]]
    max_queued: NotRequired[Union["Enforcement", None]]
    memory_per_query_bytes: NotRequired[Union["Enforcement", None]]
    time_limit_seconds: NotRequired[Union["Enforcement", None]]


class Limits(TypedDict):
    """The limits of an agent, or a workspace's defaults. `None`: not set here."""

    agent_memory_bytes: NotRequired[Union[int, None]]
    max_calls_at_once: NotRequired[Union[int, None]]
    max_concurrent: NotRequired[Union[int, None]]
    max_query_seconds: NotRequired[Union[int, None]]
    max_queued: NotRequired[Union[int, None]]
    max_result_bytes: NotRequired[Union[int, None]]
    max_result_rows: NotRequired[Union[int, None]]
    max_scan_bytes: NotRequired[Union[int, None]]
    per_query_memory_bytes: NotRequired[Union[int, None]]
    scan_budget_bytes: NotRequired[Union[int, None]]
    scan_budget_period: NotRequired[Union["BudgetPeriod", None]]
    tool_calls_per_minute: NotRequired[Union[int, None]]


class LimitsBody(TypedDict):
    """The body of `GET /api/v1/limits`."""

    enabled: Required[bool]
    organization: NotRequired[Union["PointsBody", None]]
    principal: NotRequired[Union["PointsBody", None]]


class LineageCoveredSource(TypedDict):
    """A source of lineage that is recorded."""

    since: Required[str]
    source: Required[str]


class LineageGraphAnswer(TypedDict):
    """The graph around a node."""

    coverage: Required[list["LineageCoveredSource"]]
    edges: Required[list["LineageGraphEdge"]]
    nodes: Required[list["LineageGraphNode"]]
    through_hidden: Required[list["LineageGraphEdge"]]
    truncated: Required[bool]


class LineageGraphEdge(TypedDict):
    """An edge of an answer: data goes from `source` to `target`."""

    source: Required[str]
    target: Required[str]


class LineageGraphNode(TypedDict):
    """A node of an answer."""

    branch_id: NotRequired[Union[str, None]]
    dropped: Required[bool]
    id: Required[str]
    kind: Required[str]
    name: NotRequired[Union[str, None]]


class LineageImpactAnswer(TypedDict):
    """What a change to a node would reach. Advisory."""

    coverage: Required[list["LineageCoveredSource"]]
    groups: Required[list["LineageImpactGroup"]]
    notice: Required[str]
    truncated: Required[bool]


class LineageImpactGroup(TypedDict):
    """The nodes of one kind that a change would reach."""

    kind: Required[str]
    nodes: Required[list["LineageGraphNode"]]


class LineageIncompleteDefinition(TypedDict):
    """A definition whose uses are not all known."""

    id: Required[str]
    kind: Required[str]
    name: Required[str]


class LineageUse(TypedDict):
    """A definition that uses the node."""

    access: Required[str]
    analysed_at: NotRequired[Union[str, None]]
    id: Required[str]
    kind: Required[str]
    name: Required[str]
    part: NotRequired[Union[str, None]]


class LineageUsedByAnswer(TypedDict):
    """What uses a node."""

    coverage: Required["LineageUsedByCoverage"]
    items: Required[list["LineageUse"]]
    next_page_token: NotRequired[Union["PageToken", None]]
    notice: Required[str]


class LineageUsedByCoverage(TypedDict):
    """What an answer about uses does not cover."""

    incomplete: Required[list["LineageIncompleteDefinition"]]
    incomplete_total: Required[int]
    not_recorded: Required[list[str]]


class ListedKernel(Kernel):
    """A kernel of the workspace's list."""

    compute: NotRequired[Union[str, None]]
    file_id: NotRequired[Union[str, None]]
    path: NotRequired[Union[str, None]]
    person: Required["NotebookPerson"]
    session_id: Required[str]


class LoadColumn(TypedDict):
    """One column to load."""

    misfit: NotRequired["LoadMisfit"]
    name: Required[str]
    type: Required[str]


class LoadFormatCsv(TypedDict):
    """Text with a separator."""

    encoding: NotRequired["LoadEncoding"]
    header: NotRequired[bool]
    multi_line: NotRequired[bool]
    separator: NotRequired[str]
    type: Required[Literal["csv"]]


class LoadFormatJson(TypedDict):
    """JSON: one object a line, or one document."""

    multi_line: NotRequired[bool]
    type: Required[Literal["json"]]


class LoadFormatParquet(TypedDict):
    """Parquet."""

    type: Required[Literal["parquet"]]


class LoadSourceFile(TypedDict):
    """One version of one file of a volume."""

    path: Required[str]
    version: Required[str]
    volume: Required[str]


class LoadTarget(TypedDict):
    """The table a load writes, by name."""

    catalog: Required[str]
    schema: Required[str]
    table: Required[str]


class LogLine(TypedDict):
    """One line of a log."""

    line: Required[str]
    offset: Required[int]


class LogPage(TypedDict):
    """`GET /runs/{run}/logs` without `follow`."""

    attempt: Required[int]
    ended: Required[bool]
    items: Required[list["LogLine"]]
    next_after: Required[int]
    repair_pass: Required[int]


class LookupAnswer(TypedDict):
    """`GET /lookup?name=` answer: every visible securable of that name. A table and a function (and each other name
    space) may share one name, so there can be more than one; `kind=` leaves at most one. No visible one is
    `404`, never an empty list."""

    items: Required[list["LookupItem"]]


class LookupItem(TypedDict):
    """One securable of a [`LookupAnswer`]."""

    full_name: Required[str]
    id: Required[str]
    kind: Required["SecurableKind"]


class MailServer(TypedDict):
    """The organization's mail server; the password is never shown."""

    encryption: Required["Encryption"]
    from_address: Required[str]
    from_name: Required[str]
    has_password: Required[bool]
    host: Required[str]
    port: Required[Union[Literal[25, 465, 587, 2525], int]]
    set_at: Required[str]
    username: NotRequired[str]
    version: Required[int]


class Maintenance(TypedDict):
    """`GET` and `PUT` answer of `/maintenance` and `/tables/{id}/maintenance`: the settings as they apply."""

    applies: Required[bool]
    can_change: Required[bool]
    orphans: Required["MaintenanceOrphans"]
    snapshot_expiry: Required["MaintenanceExpiry"]
    version: Required[int]


class MaintenanceExpiry(TypedDict):
    """How long a table's old snapshots stay."""

    enabled: Required["MaintenanceFlag"]
    keep_days: Required["MaintenanceNumber"]
    keep_last: Required["MaintenanceNumber"]


class MaintenanceExpiryUpdate(TypedDict):
    """`snapshot_expiry` of a [`MaintenanceUpdate`]."""

    enabled: NotRequired[Union[bool, None]]
    keep_days: NotRequired[Union[int, None]]
    keep_last: NotRequired[Union[int, None]]


class MaintenanceFlag(TypedDict):
    """A maintenance setting that is on or off."""

    inherited: Required[bool]
    source: Required["MaintenanceSource"]
    value: Required[bool]


class MaintenanceNumber(TypedDict):
    """A maintenance setting that is a number."""

    ceiling: Required[int]
    floor: Required[int]
    inherited: Required[int]
    source: Required["MaintenanceSource"]
    value: Required[int]


class MaintenanceOrphans(TypedDict):
    """What happens to files no snapshot refers to."""

    enabled: Required["MaintenanceFlag"]
    older_than_days: Required["MaintenanceNumber"]


class MaintenanceOrphansUpdate(TypedDict):
    """`orphans` of a [`MaintenanceUpdate`]."""

    enabled: NotRequired[Union[bool, None]]
    older_than_days: NotRequired[Union[int, None]]


class MaintenanceUpdate(TypedDict):
    """`PUT /maintenance` and `PUT /tables/{id}/maintenance` body: all of this level's own settings. A key left out, or
    `null`, is inherited. Takes `If-Match`."""

    orphans: NotRequired["MaintenanceOrphansUpdate"]
    snapshot_expiry: NotRequired["MaintenanceExpiryUpdate"]


class McpToken(TypedDict):
    """An MCP client's tokens (RFC 6749 section 5.1)."""

    access_token: Required["Secret"]
    expires_in: Required[int]
    refresh_token: NotRequired["Secret"]
    token_type: Required[str]


class McpTokenError(TypedDict):
    """Why no token was issued (RFC 6749 section 5.2)."""

    error: Required[str]
    error_description: Required[str]


class McpTokenRequest(TypedDict):
    """`POST /api/v1/auth/mcp-token` (RFC 6749 sections 4.1.3, 4.4 and 6, RFC 8707). Every field may be missing here, so
    that a missing one is answered as the RFC says; a field not named here is ignored."""

    client_id: NotRequired[str]
    client_secret: NotRequired["Secret"]
    code: NotRequired["Secret"]
    code_verifier: NotRequired["Secret"]
    grant_type: NotRequired[str]
    redirect_uri: NotRequired[str]
    refresh_token: NotRequired["Secret"]
    resource: NotRequired[str]


class Me(TypedDict):
    """The caller, as `GET /api/v1/me` answers."""

    email: NotRequired[str]
    id: Required[str]
    max_token_lifetime_days: Required[int]
    name: Required[str]
    organization_admin: Required[bool]
    theme: Required["Theme"]
    time_zone: NotRequired[str]
    version: Required[int]


class MePatch(TypedDict):
    """`PATCH /api/v1/me` (a JSON merge patch)."""

    name: NotRequired[str]
    theme: NotRequired[Literal["system", "light", "dark"]]
    time_zone: NotRequired[Union[Literal["Africa/Abidjan", "Africa/Accra", "Africa/Addis_Ababa", "Africa/Algiers", "Africa/Asmara", "Africa/Bamako", "Africa/Bangui", "Africa/Banjul", "Africa/Bissau", "Africa/Blantyre", "Africa/Brazzaville", "Africa/Bujumbura", "Africa/Cairo", "Africa/Casablanca", "Africa/Ceuta", "Africa/Conakry", "Africa/Dakar", "Africa/Dar_es_Salaam", "Africa/Djibouti", "Africa/Douala", "Africa/El_Aaiun", "Africa/Freetown", "Africa/Gaborone", "Africa/Harare", "Africa/Johannesburg", "Africa/Juba", "Africa/Kampala", "Africa/Khartoum", "Africa/Kigali", "Africa/Kinshasa", "Africa/Lagos", "Africa/Libreville", "Africa/Lome", "Africa/Luanda", "Africa/Lubumbashi", "Africa/Lusaka", "Africa/Malabo", "Africa/Maputo", "Africa/Maseru", "Africa/Mbabane", "Africa/Mogadishu", "Africa/Monrovia", "Africa/Nairobi", "Africa/Ndjamena", "Africa/Niamey", "Africa/Nouakchott", "Africa/Ouagadougou", "Africa/Porto-Novo", "Africa/Sao_Tome", "Africa/Tripoli", "Africa/Tunis", "Africa/Windhoek", "America/Adak", "America/Anchorage", "America/Anguilla", "America/Antigua", "America/Araguaina", "America/Argentina/Buenos_Aires", "America/Argentina/Catamarca", "America/Argentina/Cordoba", "America/Argentina/Jujuy", "America/Argentina/La_Rioja", "America/Argentina/Mendoza", "America/Argentina/Rio_Gallegos", "America/Argentina/Salta", "America/Argentina/San_Juan", "America/Argentina/San_Luis", "America/Argentina/Tucuman", "America/Argentina/Ushuaia", "America/Aruba", "America/Asuncion", "America/Atikokan", "America/Bahia", "America/Bahia_Banderas", "America/Barbados", "America/Belem", "America/Belize", "America/Blanc-Sablon", "America/Boa_Vista", "America/Bogota", "America/Boise", "America/Cambridge_Bay", "America/Campo_Grande", "America/Cancun", "America/Caracas", "America/Cayenne", "America/Cayman", "America/Chicago", "America/Chihuahua", "America/Ciudad_Juarez", "America/Costa_Rica", "America/Coyhaique", "America/Creston", "America/Cuiaba", "America/Curacao", "America/Danmarkshavn", "America/Dawson", "America/Dawson_Creek", "America/Denver", "America/Detroit", "America/Dominica", "America/Edmonton", "America/Eirunepe", "America/El_Salvador", "America/Fort_Nelson", "America/Fortaleza", "America/Glace_Bay", "America/Goose_Bay", "America/Grand_Turk", "America/Grenada", "America/Guadeloupe", "America/Guatemala", "America/Guayaquil", "America/Guyana", "America/Halifax", "America/Havana", "America/Hermosillo", "America/Indiana/Indianapolis", "America/Indiana/Knox", "America/Indiana/Marengo", "America/Indiana/Petersburg", "America/Indiana/Tell_City", "America/Indiana/Vevay", "America/Indiana/Vincennes", "America/Indiana/Winamac", "America/Inuvik", "America/Iqaluit", "America/Jamaica", "America/Juneau", "America/Kentucky/Louisville", "America/Kentucky/Monticello", "America/La_Paz", "America/Lima", "America/Los_Angeles", "America/Maceio", "America/Managua", "America/Manaus", "America/Martinique", "America/Matamoros", "America/Mazatlan", "America/Menominee", "America/Merida", "America/Metlakatla", "America/Mexico_City", "America/Miquelon", "America/Moncton", "America/Monterrey", "America/Montevideo", "America/Montserrat", "America/Nassau", "America/New_York", "America/Nome", "America/Noronha", "America/North_Dakota/Beulah", "America/North_Dakota/Center", "America/North_Dakota/New_Salem", "America/Nuuk", "America/Ojinaga", "America/Panama", "America/Paramaribo", "America/Phoenix", "America/Port-au-Prince", "America/Port_of_Spain", "America/Porto_Velho", "America/Puerto_Rico", "America/Punta_Arenas", "America/Rankin_Inlet", "America/Recife", "America/Regina", "America/Resolute", "America/Rio_Branco", "America/Santarem", "America/Santiago", "America/Santo_Domingo", "America/Sao_Paulo", "America/Scoresbysund", "America/Sitka", "America/St_Johns", "America/St_Kitts", "America/St_Lucia", "America/St_Thomas", "America/St_Vincent", "America/Swift_Current", "America/Tegucigalpa", "America/Thule", "America/Tijuana", "America/Toronto", "America/Tortola", "America/Vancouver", "America/Whitehorse", "America/Winnipeg", "America/Yakutat", "Antarctica/Casey", "Antarctica/Davis", "Antarctica/DumontDUrville", "Antarctica/Macquarie", "Antarctica/Mawson", "Antarctica/McMurdo", "Antarctica/Palmer", "Antarctica/Rothera", "Antarctica/Syowa", "Antarctica/Troll", "Antarctica/Vostok", "Asia/Aden", "Asia/Almaty", "Asia/Amman", "Asia/Anadyr", "Asia/Aqtau", "Asia/Aqtobe", "Asia/Ashgabat", "Asia/Atyrau", "Asia/Baghdad", "Asia/Bahrain", "Asia/Baku", "Asia/Bangkok", "Asia/Barnaul", "Asia/Beirut", "Asia/Bishkek", "Asia/Brunei", "Asia/Chita", "Asia/Colombo", "Asia/Damascus", "Asia/Dhaka", "Asia/Dili", "Asia/Dubai", "Asia/Dushanbe", "Asia/Famagusta", "Asia/Gaza", "Asia/Hebron", "Asia/Ho_Chi_Minh", "Asia/Hong_Kong", "Asia/Hovd", "Asia/Irkutsk", "Asia/Jakarta", "Asia/Jayapura", "Asia/Jerusalem", "Asia/Kabul", "Asia/Kamchatka", "Asia/Karachi", "Asia/Kathmandu", "Asia/Khandyga", "Asia/Kolkata", "Asia/Krasnoyarsk", "Asia/Kuala_Lumpur", "Asia/Kuching", "Asia/Kuwait", "Asia/Macau", "Asia/Magadan", "Asia/Makassar", "Asia/Manila", "Asia/Muscat", "Asia/Nicosia", "Asia/Novokuznetsk", "Asia/Novosibirsk", "Asia/Omsk", "Asia/Oral", "Asia/Phnom_Penh", "Asia/Pontianak", "Asia/Pyongyang", "Asia/Qatar", "Asia/Qostanay", "Asia/Qyzylorda", "Asia/Riyadh", "Asia/Sakhalin", "Asia/Samarkand", "Asia/Seoul", "Asia/Shanghai", "Asia/Singapore", "Asia/Srednekolymsk", "Asia/Taipei", "Asia/Tashkent", "Asia/Tbilisi", "Asia/Tehran", "Asia/Thimphu", "Asia/Tokyo", "Asia/Tomsk", "Asia/Ulaanbaatar", "Asia/Urumqi", "Asia/Ust-Nera", "Asia/Vientiane", "Asia/Vladivostok", "Asia/Yakutsk", "Asia/Yangon", "Asia/Yekaterinburg", "Asia/Yerevan", "Atlantic/Azores", "Atlantic/Bermuda", "Atlantic/Canary", "Atlantic/Cape_Verde", "Atlantic/Faroe", "Atlantic/Madeira", "Atlantic/Reykjavik", "Atlantic/South_Georgia", "Atlantic/St_Helena", "Atlantic/Stanley", "Australia/Adelaide", "Australia/Brisbane", "Australia/Broken_Hill", "Australia/Darwin", "Australia/Eucla", "Australia/Hobart", "Australia/Lindeman", "Australia/Lord_Howe", "Australia/Melbourne", "Australia/Perth", "Australia/Sydney", "Etc/GMT", "Etc/GMT+1", "Etc/GMT+10", "Etc/GMT+11", "Etc/GMT+12", "Etc/GMT+2", "Etc/GMT+3", "Etc/GMT+4", "Etc/GMT+5", "Etc/GMT+6", "Etc/GMT+7", "Etc/GMT+8", "Etc/GMT+9", "Etc/GMT-1", "Etc/GMT-10", "Etc/GMT-11", "Etc/GMT-12", "Etc/GMT-13", "Etc/GMT-14", "Etc/GMT-2", "Etc/GMT-3", "Etc/GMT-4", "Etc/GMT-5", "Etc/GMT-6", "Etc/GMT-7", "Etc/GMT-8", "Etc/GMT-9", "Etc/UTC", "Europe/Amsterdam", "Europe/Andorra", "Europe/Astrakhan", "Europe/Athens", "Europe/Belgrade", "Europe/Berlin", "Europe/Brussels", "Europe/Bucharest", "Europe/Budapest", "Europe/Chisinau", "Europe/Copenhagen", "Europe/Dublin", "Europe/Gibraltar", "Europe/Guernsey", "Europe/Helsinki", "Europe/Isle_of_Man", "Europe/Istanbul", "Europe/Jersey", "Europe/Kaliningrad", "Europe/Kirov", "Europe/Kyiv", "Europe/Lisbon", "Europe/Ljubljana", "Europe/London", "Europe/Luxembourg", "Europe/Madrid", "Europe/Malta", "Europe/Minsk", "Europe/Monaco", "Europe/Moscow", "Europe/Oslo", "Europe/Paris", "Europe/Prague", "Europe/Riga", "Europe/Rome", "Europe/Samara", "Europe/Sarajevo", "Europe/Saratov", "Europe/Simferopol", "Europe/Skopje", "Europe/Sofia", "Europe/Stockholm", "Europe/Tallinn", "Europe/Tirane", "Europe/Ulyanovsk", "Europe/Vaduz", "Europe/Vienna", "Europe/Vilnius", "Europe/Volgograd", "Europe/Warsaw", "Europe/Zagreb", "Europe/Zurich", "Factory", "Indian/Antananarivo", "Indian/Chagos", "Indian/Christmas", "Indian/Cocos", "Indian/Comoro", "Indian/Kerguelen", "Indian/Mahe", "Indian/Maldives", "Indian/Mauritius", "Indian/Mayotte", "Indian/Reunion", "Pacific/Apia", "Pacific/Auckland", "Pacific/Bougainville", "Pacific/Chatham", "Pacific/Chuuk", "Pacific/Easter", "Pacific/Efate", "Pacific/Fakaofo", "Pacific/Fiji", "Pacific/Funafuti", "Pacific/Galapagos", "Pacific/Gambier", "Pacific/Guadalcanal", "Pacific/Guam", "Pacific/Honolulu", "Pacific/Kanton", "Pacific/Kiritimati", "Pacific/Kosrae", "Pacific/Kwajalein", "Pacific/Majuro", "Pacific/Marquesas", "Pacific/Midway", "Pacific/Nauru", "Pacific/Niue", "Pacific/Norfolk", "Pacific/Noumea", "Pacific/Pago_Pago", "Pacific/Palau", "Pacific/Pitcairn", "Pacific/Pohnpei", "Pacific/Port_Moresby", "Pacific/Rarotonga", "Pacific/Saipan", "Pacific/Tahiti", "Pacific/Tarawa", "Pacific/Tongatapu", "Pacific/Wake", "Pacific/Wallis", "UTC", None], None]]


class Member(TypedDict):
    """A member of a team or of a workspace."""

    added_at: Required[str]
    email: NotRequired[str]
    id: Required[str]
    name: Required[str]
    principal: Required["PrincipalRef"]
    through: NotRequired[list["PrincipalRef"]]


class MoveAnswer(TypedDict):
    """The answer to `:move`."""

    file: NotRequired["FileEntry"]
    moved: Required[int]


class MoveRequest(TypedDict):
    """`POST /volumes/{vol}/files/{path}:move`: moves a file inside its volume or, when both paths end in `/`, every file
    of a folder."""

    if_version: NotRequired[str]
    to: Required[str]


class MuteAnswer(TypedDict):
    """`PUT` and `DELETE /tables/{id}/stats/mute` answer: the table's mute after the call."""

    id: Required[str]
    muted_at: NotRequired[Union[str, None]]


class Named(TypedDict):
    """The body that makes or renames a team or a service principal (a merge patch for a rename)."""

    name: Required[str]


class NetworkAllowlist(TypedDict):
    """The workspace's network allowlist."""

    entries: Required[list["NetworkAllowlistEntry"]]
    mode: Required["NetworkAllowlistMode"]
    version: Required[int]


class NetworkAllowlistEntry(TypedDict):
    """One network of the list."""

    cidr: Required[str]
    label: NotRequired[str]


class NetworkAllowlistPut(TypedDict):
    """A whole new list."""

    confirm: NotRequired[bool]
    entries: Required[list["NetworkAllowlistEntry"]]
    mode: Required[Literal["off", "allowlist", "private_link_only"]]


class NetworkAllowlistTest(TypedDict):
    """An address to check."""

    address: Required[str]


class NetworkAllowlistTested(TypedDict):
    """What the saved list does with a public connection from the address."""

    address: Required[str]
    allowed: Required[bool]
    matched: NotRequired[Union[str, None]]
    mode: Required["NetworkAllowlistMode"]
    version: Required[int]


class NewAlertRule(TypedDict):
    """The body of a create."""

    destinations: NotRequired[list[dict[str, Any]]]
    enabled: NotRequired[bool]
    for_seconds: NotRequired[int]
    kind: Required[str]
    name: Required[str]
    params: NotRequired[dict[str, Any]]


class NewCredential(AgentCredential):
    """The answer to a new credential: the only place its secret is ever shown."""

    client_secret: Required["Secret"]


class NewFlagRule(TypedDict):
    """The body of a rule."""

    expires_at: NotRequired[Union[str, None]]
    value: Required["FlagValue"]


class NewMailServer(TypedDict):
    """`PUT /api/v1/org/mail`."""

    encryption: Required[Literal["tls", "starttls", "none"]]
    from_address: Required[str]
    from_name: NotRequired[str]
    host: Required[str]
    password: NotRequired["Secret"]
    port: Required[Literal[25, 465, 587, 2525]]
    username: NotRequired[str]


class NewMember(TypedDict):
    """The body that adds a member."""

    principal: Required[str]


class NewOidcProvider(TypedDict):
    """The body that adds an OIDC provider."""

    client_id: Required[str]
    client_secret_ref: Required[str]
    issuer: Required[str]
    name: Required[str]
    owns_email_domains: NotRequired[bool]


class NewPasskey(TypedDict):
    """`POST /api/v1/me/credentials/passkey:finish`: the authenticator's answer and, optionally, the passkey's name."""

    challenge_id: Required[str]
    credential: Required[dict[str, Any]]
    name: NotRequired[str]


class NewPerson(TypedDict):
    """`POST /api/v1/org/people`: adds a `pending` person and makes an invitation."""

    email: Required[str]
    name: Required[str]


class NewTag(TypedDict):
    """The body of `POST /api/v1/w/{ws}/tags`."""

    allowed_values: NotRequired[list[str]]
    description: NotRequired[str]
    key: Required[str]


class NewTagPolicy(TypedDict):
    """The body of `POST /api/v1/w/{ws}/tags/{tag}/policies`."""

    except_teams: NotRequired[list[str]]
    expression: Required[str]
    kind: Required[Literal["mask", "row_filter"]]
    value: NotRequired[str]


class NewToken(TypedDict):
    """The body that makes a token."""

    expires_at: NotRequired[str]
    name: Required[str]
    scope: NotRequired[Literal["read", "run", "write"]]
    workspaces: NotRequired[list["WorkspaceId"]]


class NewTrustRule(TypedDict):
    """The body that makes a trust rule."""

    claims: Required[dict[str, str]]
    expires_at: NotRequired[str]
    issuer: NotRequired[str]
    keys: NotRequired[dict[str, Any]]
    never_expires: NotRequired[bool]
    provider: Required[Literal["github", "gitlab", "kubernetes"]]
    scope: NotRequired[Literal["read", "run", "write"]]
    token_minutes: NotRequired[int]
    workspaces: NotRequired[list["WorkspaceId"]]


class NewWebhook(TypedDict):
    """The body of a create."""

    events: Required[list[str]]
    name: Required[str]
    url: Required[str]


class NotMetered(TypedDict):
    """A compute whose running time nobody measures."""

    id: Required[str]
    name: Required[str]


class NotebookHandover(TypedDict):
    """Editing is being handed over to the caller."""

    holder: Required["NotebookPerson"]
    retry_after_ms: Required[int]
    state: Required["HandoverState"]


class NotebookPerson(TypedDict):
    """A person, as others see them."""

    id: Required[str]
    name: Required[str]


class NotebookPresence(TypedDict):
    """Who is editing a notebook."""

    file_id: Required[str]
    holder: NotRequired[Union["NotebookPerson", None]]
    since: NotRequired[Union[str, None]]


class NotebookSession(TypedDict):
    """A person's session for one notebook."""

    compute: NotRequired[Union[str, None]]
    created_at: Required[str]
    file_id: Required[str]
    id: Required[str]
    kernels: Required[list["Kernel"]]


class NotebookTicket(TypedDict):
    """A ticket for the notebook paths of the data plane."""

    expires_at: Required[str]
    generation: NotRequired[Union[int, None]]
    right: Required["TicketRight"]
    ticket: Required[str]


class NotebookTicketRequest(TypedDict):
    """Asks for a ticket, for a notebook or for a Git copy: exactly one of `file_id` and `git_copy_id`."""

    file_id: NotRequired[Union[str, None]]
    git_copy_id: NotRequired[Union[str, None]]
    kernel_id: NotRequired[Union[str, None]]
    right: Required[Literal["read", "edit", "run"]]
    take_over: NotRequired[Union[bool, None]]


class Notice(TypedDict):
    """A notice: a change that concerns the caller (`api.md` section 3)."""

    created_at: Required[str]
    dismissed_at: NotRequired[str]
    id: Required["NoticeId"]
    kind: Required[str]
    subject_id: Required[str]
    subject_kind: Required[str]
    workspace: NotRequired["WorkspaceId"]


class ObjectAuthor(TypedDict):
    """Who made an object or saved a version."""

    id: Required[str]
    kind: Required[str]
    name: Required[str]


ObjectDiff = TypedDict(
    "ObjectDiff",
    {
        "changes": "Required[list[\"Change\"]]",
        "from": "Required[int]",
        "to": "Required[int]",
    },
)


class ObjectExport(TypedDict):
    """An object as a `krishiv.yaml` project writes it. Deploying it unchanged changes nothing."""

    address: Required[str]
    spec: Required[dict[str, Any]]


class ObjectGrants(TypedDict):
    """The grants of one object (`GET …/grants?object=<kind>/<id>`)."""

    items: Required[list["Grant"]]
    owner: NotRequired["PrincipalRef"]
    warnings: Required[list["GrantWarning"]]


class ObjectItem(TypedDict):
    """`GET /schemas/{sch}/objects` item and `GET /objects/{id}` answer: any object, its kind-specific fields in
    `details`: a table's `format`, `location`, `managed` and `stored_bytes`; a volume's `kind` and `versions`; a view's
    `security`; a function's `language` and `security`. `GET /objects/{id}` adds what takes `READ` on the object: a view's
    `dialects`; and of a function the `signature` for who may `RUN` it and the `body` for who has `MANAGE`. A snapshot id
    in `details` is a string."""

    columns: NotRequired[list["CatalogColumn"]]
    comment: NotRequired[Union[str, None]]
    created_at: Required[str]
    details: Required[dict[str, Any]]
    full_name: Required[str]
    id: Required[str]
    kind: Required["SecurableKind"]
    name: Required[str]
    owner: Required[str]
    schema_id: Required[str]
    updated_at: Required[str]
    version: Required[int]


class ObjectPatch(TypedDict):
    """`PATCH /objects/{id}` body: a JSON merge patch; a field left out is unchanged, so `{}` changes nothing.
    Takes `If-Match`."""

    comment: NotRequired[Union[str, None]]


class ObjectSummary(TypedDict):
    """One object in a list, without its document."""

    created_at: Required[str]
    created_by: Required["ObjectAuthor"]
    id: Required[str]
    name: Required[str]
    privileges: Required[list["ObjectPrivilege"]]
    title: Required[str]
    updated_at: Required[str]
    version: Required[int]


class ObjectVersion(TypedDict):
    """One kept version. A save takes the place of the newest version when the same person made that one and it was
    first written less than a minute ago; any other save, and every restore, adds one. So `number` counts the kept versions, not the saves, and is not the object's `version`."""

    author: Required["ObjectAuthor"]
    id: Required[str]
    note: NotRequired[Union[str, None]]
    number: Required[int]
    saved_at: Required[str]


class OidcBegin(TypedDict):
    """`POST /api/v1/auth/oidc/{provider}:begin`: an optional body (a `POST` with no `Content-Type` and no content
    means `next` absent)."""

    next: NotRequired[Union[str, None]]


class OidcChoice(TypedDict):
    """An OIDC provider as the sign-in page offers it."""

    id: Required["OidcProviderId"]
    name: Required[str]


class OidcProvider(TypedDict):
    """An organization's OIDC provider."""

    client_id: Required[str]
    client_secret_ref: Required[str]
    enabled: Required[bool]
    id: Required["OidcProviderId"]
    issuer: Required[str]
    name: Required[str]
    owns_email_domains: Required[bool]
    version: Required[int]


class OidcProviderPatch(TypedDict):
    """`PATCH /api/v1/org/oidc-providers/{provider}` (a JSON merge patch). Disabling the only provider of an
    organization admin under `oidc_only` is `409 admins_would_lose_access`."""

    client_secret_ref: NotRequired[str]
    enabled: NotRequired[bool]
    name: NotRequired[str]
    owns_email_domains: NotRequired[bool]


class Onboarding(TypedDict):
    """The answer of `GET /api/v1/w/{ws}/onboarding`."""

    dismissed: Required[bool]
    sample: Required["OnboardingSample"]
    steps: Required[list["OnboardingStep"]]
    workspace_id: Required[str]


class OnboardingSample(TypedDict):
    """The workspace's sample."""

    operation: Required[Union[str, None]]
    state: Required["OnboardingSampleState"]


OnboardingStep = TypedDict(
    "OnboardingStep",
    {
        "at": "Required[Union[str, None]]",
        "done": "Required[bool]",
        "from": "Required[str]",
        "step": "Required[\"OnboardingStepName\"]",
    },
)


class OneTimeCode(TypedDict):
    """`POST /api/v1/auth/totp`: the second step by a one-time code, or by one of the recovery codes."""

    code: Required["Secret"]


class OneUseCode(TypedDict):
    """A one-use code shown once to the admin: an invitation or a reset."""

    code: Required["Secret"]
    email: Required["EmailResult"]
    expires_at: Required[str]
    url: Required["Secret"]


class Operation(TypedDict):
    """An operation as the API answers it."""

    created_at: Required[str]
    error: NotRequired[Any]
    finished_at: NotRequired[Union[str, None]]
    id: Required["OperationId"]
    kind: Required[str]
    progress: NotRequired[Any]
    result: NotRequired["ResourceRef"]
    state: Required["OperationState"]
    target: Required["ResourceRef"]


class OrgGrantChange(TypedDict):
    """The body of `POST` (adds) and `DELETE` (removes) of `/org/grants`. An add that exists and a remove that does not
    are no change and write nothing."""

    expires_at: NotRequired[Union[str, None]]
    grantee: Required[str]
    kind: NotRequired[str]
    object: Required[str]
    verbs: Required[list[str]]


class OrgNamed(TypedDict):
    """The body that renames the organization: the same wire shape as the other name bodies (one `name`), with the
    organization name's rules in its schema."""

    name: Required[str]


class OrgQuotaValues(TypedDict):
    """The body that sets the organization's limits."""

    compute_vcpus: Required[Union[int, None]]


class OrgQuotas(TypedDict):
    """The organization's limits; `null` is no limit."""

    compute_vcpus: Required[Union[int, None]]
    version: Required[int]


class Organization(TypedDict):
    """The caller's organization."""

    created_at: Required[str]
    id: Required["OrgId"]
    name: Required[str]
    region: Required[str]
    version: Required[int]


class Overview(TypedDict):
    """`GET /api/v1/org/overview`: the organization on one screen. A section whose module this install does not have is
    absent, never empty."""

    administrators: Required["OverviewAdministrators"]
    attention: Required[list["Attention"]]
    organization: Required["OverviewOrganization"]
    people: Required["OverviewPeople"]
    sign_in: Required["OverviewSignIn"]
    system: NotRequired["OverviewSystem"]
    workspaces: Required["OverviewWorkspaces"]


class OverviewAdministrators(TypedDict):
    """The overview's administrators."""

    items: Required[list["PrincipalRef"]]
    total: Required[int]


class OverviewOrganization(TypedDict):
    """The overview's organization."""

    created_at: Required[str]
    edition: Required["Edition"]
    name: Required[str]
    version: Required[str]


class OverviewPeople(TypedDict):
    """The overview's counts of people and of what acts for them."""

    active: Required[int]
    active_tokens: Required[int]
    deactivated: Required[int]
    invitations_expired: Required[int]
    invitations_expiring: Required[int]
    invited: Required[int]
    needs_reset: Required[int]
    service_principals: Required[int]
    teams: Required[int]


class OverviewProvider(TypedDict):
    """An OIDC provider as the overview names it."""

    enabled: Required[bool]
    name: Required[str]


class OverviewSignIn(TypedDict):
    """The overview's sign-in section."""

    methods: Required[str]
    oidc_providers: Required[list["OverviewProvider"]]
    oidc_providers_total: Required[int]


class OverviewSystem(TypedDict):
    """The overview's system section; `GET /api/v1/org/system/health` has the parts."""

    state: Required["HealthState"]


class OverviewWorkspace(TypedDict):
    """A workspace as the overview names it."""

    id: Required["WorkspaceId"]
    name: Required[str]
    state: Required["WorkspaceState"]


class OverviewWorkspaces(TypedDict):
    """The overview's workspaces."""

    items: Required[list["OverviewWorkspace"]]
    total: Required[int]


class OwnedObject(TypedDict):
    """One object a person owns."""

    id: Required[str]
    kind: Required[str]
    name: Required[str]
    workspace: Required["WorkspaceId"]


class Panel(TypedDict):
    """One panel: one query and one visualisation, at a place on the grid."""

    grid: Required["GridPos"]
    id: Required[str]
    source: Required["PanelSource"]
    title: Required[str]
    viz: Required["Viz"]


class PanelRef(TypedDict):
    """A panel of a dashboard."""

    dashboard: Required[str]
    panel: Required[str]


class PanelRun(TypedDict):
    """One panel of a run. A panel that could not start leaves the others alone."""

    error_class: NotRequired[Union[str, None]]
    error_message: NotRequired[Union[str, None]]
    panel: Required[str]
    statement_id: NotRequired[Union[str, None]]


class PanelSourceNone(TypedDict):
    """No rows: a text panel."""

    type: Required[Literal["none"]]


class PanelSourceSavedQuery(TypedDict):
    """A saved query, by name (it has its own versions)."""

    name: Required[str]
    type: Required[Literal["saved_query"]]


class PanelSourceSql(TypedDict):
    """SQL kept in the dashboard itself."""

    sql: Required[str]
    type: Required[Literal["sql"]]


class Parameter(TypedDict):
    """A named, typed parameter of a saved query."""

    default: NotRequired[Union[str, None]]
    name: Required[str]
    type: Required["ParameterType"]


class PartReport(TypedDict):
    """One part of the page."""

    counts: NotRequired[dict[str, int]]
    fix: NotRequired[Union[str, None]]
    part: Required[str]
    queue_wait_p95_ms: NotRequired[Union[int, None]]
    reason: NotRequired[Union["PartReason", None]]
    state: Required["HealthState"]
    top_failures: NotRequired[list["FailureCount"]]
    window: NotRequired[Union[str, None]]


class PasskeyChallenge(TypedDict):
    """A WebAuthn ceremony's first half: the options for the browser's authenticator call."""

    challenge_id: Required[str]
    options: Required[Any]


class PasskeyResponse(TypedDict):
    """A WebAuthn ceremony's second half: what the authenticator answered."""

    challenge_id: Required[str]
    credential: Required[dict[str, Any]]


class PasswordChange(TypedDict):
    """`POST /api/v1/me/credentials/password:change`."""

    current: Required["Secret"]
    new: Required["Secret"]


class PasswordSignIn(TypedDict):
    """`POST /api/v1/auth/password`."""

    email: Required[str]
    password: Required["Secret"]


class PatchJob(TypedDict):
    """`PATCH /jobs/{job}`: the fields sent are changed; a `definition` replaces the whole definition (it is not merged
    into the old one) and makes a new version."""

    cost_tags: NotRequired[dict[str, Union[str, None]]]
    definition: NotRequired[Union[dict[str, Any], None]]
    name: NotRequired[Union[str, None]]
    owner_team_id: NotRequired[Union[str, None]]
    run_as: NotRequired[Union[str, None]]


class PatchPipeline(TypedDict):
    """What to change of a pipeline. An absent field stays as it is."""

    description: NotRequired[Union[str, None]]
    files: NotRequired[Union[list["PipelineFile"], None]]
    name: NotRequired[Union[str, None]]


class Person(TypedDict):
    """A person of the organization."""

    created_at: Required[str]
    email: Required[str]
    id: Required["PersonId"]
    last_sign_in_at: NotRequired[str]
    name: Required[str]
    needs_reset: Required[bool]
    state: Required["PersonState"]
    teams: Required[list["TeamRef"]]
    version: Required[int]
    workspaces: Required[list["WorkspaceRole"]]


class PersonPatch(TypedDict):
    """`PATCH /api/v1/org/people/{person}` (a JSON merge patch)."""

    name: NotRequired[str]


class Pipeline(TypedDict):
    """A pipeline."""

    created_at: Required[str]
    current_version: Required[int]
    deleted_at: NotRequired[str]
    description: Required[str]
    id: Required[str]
    managed_by: Required[str]
    mode: Required[str]
    name: Required[str]
    owner: Required["PipelinePrincipal"]
    run_as: Required["PipelinePrincipal"]
    state: NotRequired[str]
    storage: Required[str]
    updated_at: Required[str]
    version: Required[int]


class PipelineChanges(TypedDict):
    """What differs between the newest version and the live one, for someone who may only read the pipeline."""

    checked: Required[bool]
    datasets: Required[list["ChangedDataset"]]
    up_to_date: Required[bool]
    version: Required[int]


class PipelineCheck(TypedDict):
    """What a check of a dataset found after a run."""

    action: Required[str]
    dataset: Required[str]
    failed_rows: NotRequired[int]
    measured_at: NotRequired[str]
    name: Required[str]
    passed_rows: NotRequired[int]
    reason: NotRequired[str]
    state: Required[str]


class PipelineEvent(TypedDict):
    """Something that happened in a run."""

    at: Required[str]
    dataset: NotRequired[str]
    detail: Required[dict[str, Any]]
    id: Required[str]
    kind: Required[str]
    run: Required[str]
    seq: Required[int]
    source: Required[str]


class PipelineFile(TypedDict):
    """One file of a pipeline."""

    content: Required[str]
    path: Required[str]


class PipelineGraph(TypedDict):
    """The graph of the deployed version."""

    datasets: Required[list["GraphDataset"]]
    hidden: Required[bool]
    version: Required[int]


class PipelinePlan(TypedDict):
    """What a deploy of the newest version would do."""

    compared_with: NotRequired[int]
    datasets: Required[list["PlannedDataset"]]
    fingerprint: Required[str]
    version: Required[int]


class PipelinePrincipal(TypedDict):
    """A person, service principal or agent."""

    id: Required[str]
    kind: Required[str]
    name: NotRequired[str]


class PipelineRun(TypedDict):
    """A run of a pipeline."""

    all_datasets: Required[bool]
    cancel_requested: Required[bool]
    checks: NotRequired[list["PipelineCheck"]]
    compute_id: NotRequired[str]
    continuous: Required[bool]
    datasets: Required[list[str]]
    ended_at: NotRequired[str]
    error_class: NotRequired[str]
    error_message: NotRequired[str]
    error_message_withheld: Required[bool]
    full_refresh: Required[list[str]]
    id: Required[str]
    include_downstream: Required[bool]
    queued_at: Required[str]
    reason: NotRequired[str]
    refreshes: NotRequired[list["DatasetRefresh"]]
    requested_by: Required["PipelinePrincipal"]
    restarts_last_hour: NotRequired[int]
    run_as: NotRequired[str]
    started_at: NotRequired[str]
    state: Required[str]
    trigger: Required[str]
    version: NotRequired[int]
    wait_reason: NotRequired[str]


class PipelineTriggerState(TypedDict):
    """A trigger and how it does."""

    attainable: NotRequired[bool]
    last_error: NotRequired[str]
    next_run_at: NotRequired[str]
    trigger: Required["CurrentPipelineTrigger"]


class PipelineTriggers(TypedDict):
    """The triggers of a pipeline."""

    triggers: Required[list["PipelineTriggerState"]]


class PipelineVersion(TypedDict):
    """One version of a pipeline's files. It never changes once saved."""

    created_at: Required[str]
    created_by: Required["PipelinePrincipal"]
    files: NotRequired[list["PipelineFile"]]
    id: Required[str]
    number: Required[int]
    source: Required[str]
    state: Required[str]


class PlanChange(TypedDict):
    """One change of a plan."""

    action: Required[str]
    address: Required[str]
    fields: NotRequired[list[str]]


class PlanDrift(TypedDict):
    """A difference that no deployment made."""

    address: Required[str]
    field: NotRequired[Union[str, None]]
    kept: Required[bool]


PlanIdentity = TypedDict(
    "PlanIdentity",
    {
        "address": "Required[str]",
        "from": "Required[str]",
        "to": "Required[str]",
    },
)


class PlanRequest(TypedDict):
    """The body of `deployments:plan`: a project, or a rollback alone."""

    bundle: NotRequired[Union[str, None]]
    isolate: NotRequired[Union[str, None]]
    params: NotRequired[Union[dict[str, str], None]]
    resources: NotRequired[Union[list["ResourceBody"], None]]
    rollback: NotRequired[Union[dict[str, Any], None]]
    run_as: NotRequired[Union[str, None]]


class PlannedDataset(TypedDict):
    """One dataset of a plan."""

    change: Required["DatasetClass"]
    decisions: Required[list["Decision"]]
    full_refresh_may_lose_data: Required[bool]
    kind: Required["DatasetKind"]
    name: Required[str]
    reads: Required[list[str]]
    reasons: Required[list[str]]
    user_code: Required[bool]
    warnings: Required[list[str]]


class PointsBody(TypedDict):
    """One holder's limit and what is left of it."""

    burst: Required[int]
    per_minute: Required[int]
    remaining: Required[int]


class PrincipalChoice(TypedDict):
    """One principal the Share picker offers: nothing else of it (no state, credentials or bindings)."""

    email: NotRequired[str]
    id: Required[str]
    kind: Required["PrincipalKind"]
    name: Required[str]


class PrincipalChoices(TypedDict):
    """The picker's answer: at most 20, no page token."""

    items: Required[list["PrincipalChoice"]]


class PrincipalRef(TypedDict):
    """A principal by kind and id."""

    id: Required[str]
    kind: Required["PrincipalKind"]
    name: NotRequired[str]


class ProjectDeployment(TypedDict):
    """One deployment."""

    by: Required[str]
    by_id: Required[str]
    cancel_asked: Required[bool]
    created_at: Required[str]
    ended_at: NotRequired[Union[str, None]]
    id: Required[str]
    outcome: Required[str]
    previous: NotRequired[Union[str, None]]
    rollback_to: NotRequired[Union[str, None]]
    run_as: NotRequired[Union["ProjectPrincipal", None]]
    state: Required[str]
    stored: Required[bool]
    version: Required[str]


class ProjectDeploymentDetail(ProjectDeployment):
    """One deployment with how far each resource is."""

    resources: Required[list["ProjectDeploymentResource"]]


class ProjectDeploymentResource(TypedDict):
    """One resource of a deployment."""

    action: Required[str]
    address: Required[str]
    error: NotRequired[Union[str, None]]
    error_class: NotRequired[Union[str, None]]
    object_id: NotRequired[Union[str, None]]
    state: Required[str]


class ProjectDrift(TypedDict):
    """What differs in the workspace from what was last deployed to a target."""

    checked_at: Required[str]
    deployment: NotRequired[Union["ProjectDeployment", None]]
    items: Required[list["ProjectDriftItem"]]


class ProjectDriftField(TypedDict):
    """A field that differs."""

    deployed: Required[Any]
    hidden: Required[bool]
    name: Required[str]
    now: Required[Any]


class ProjectDriftItem(TypedDict):
    """An object that was changed outside the project since it was last deployed."""

    address: Required[str]
    change: Required[str]
    fields: Required[list["ProjectDriftField"]]
    object_id: NotRequired[Union[str, None]]


class ProjectPlan(TypedDict):
    """A plan, as `deployments:plan` answers it."""

    base: NotRequired[Union[str, None]]
    base_deployment: NotRequired[Union[str, None]]
    changes: Required[list["PlanChange"]]
    drift: Required[list["PlanDrift"]]
    expires_at: Required[str]
    id: Required[str]
    identities: Required[list["PlanIdentity"]]
    kept: Required[list[str]]
    rollback_to: NotRequired[Union[str, None]]
    target: Required[str]
    unchanged: Required[bool]
    version: Required[str]


class ProjectPrincipal(TypedDict):
    """A person or service principal, as these answers name one."""

    active: Required[bool]
    id: Required[str]
    name: Required[str]


class ProjectTarget(TypedDict):
    """One target."""

    current: NotRequired[Union["ProjectDeployment", None]]
    owner: NotRequired[Union["ProjectPrincipal", None]]
    people: NotRequired[Union[list["ProjectTargetPerson"], None]]
    people_truncated: Required[bool]
    per_person: Required[bool]
    project: Required[str]
    target: Required[str]


class ProjectTargetItem(TypedDict):
    """A target in the list of projects."""

    current_deployment: NotRequired[Union[str, None]]
    inactive_people: NotRequired[Union[int, None]]
    owner: NotRequired[Union["ProjectPrincipal", None]]
    people: NotRequired[Union[int, None]]
    per_person: Required[bool]
    project: Required[str]
    target: Required[str]


class ProjectTargetPerson(TypedDict):
    """One person's row of a per-person target."""

    current_deployment: NotRequired[Union[str, None]]
    person: Required["ProjectPrincipal"]


class Proposal(TypedDict):
    """A proposal as a list shows it."""

    created_at: Required[str]
    decided_by: NotRequired[Union["PrincipalRef", None]]
    error_class: NotRequired[Union[str, None]]
    expires_at: Required[str]
    id: Required["ProposalId"]
    kind: Required["ProposalKind"]
    object_id: Required[str]
    object_type: Required[str]
    proposer: Required["PrincipalRef"]
    state: Required["ProposalState"]
    summary: Required[str]
    target: Required[str]
    verb: Required[str]


class ProposalDetail(Proposal):
    """`GET /w/{ws}/proposals/{proposal}`: with everything the person decides on."""

    payload: Required["ProposalPayload"]


class ProviderCheck(TypedDict):
    """One check of a provider's test."""

    check: Required[str]
    outcome: Required[str]


class ProviderTest(TypedDict):
    """`POST /api/v1/org/oidc-providers/{provider}:test`."""

    checks: Required[list["ProviderCheck"]]


class PurgeAnswer(TypedDict):
    """`POST /{catalogs|schemas|objects}/{id}:purge` answer: what is gone for good. The rows are out of the trash for every
    reader once this is answered; the sweeper deletes their files and rows after it."""

    id: Required[str]
    kind: Required["SecurableKind"]
    purged_bytes: Required[int]
    purged_rows: Required[int]


class QueryRecord(TypedDict):
    """One query, live or ended: one shape for both phases. Fields only an ended query has are absent on a live one."""

    actor_id: NotRequired[Union[str, None]]
    actor_kind: NotRequired[Union[str, None]]
    actor_name: NotRequired[Union[str, None]]
    bytes_scanned: NotRequired[Union[int, None]]
    cancel_reason: NotRequired[Union[str, None]]
    compute_id: Required[str]
    compute_name: NotRequired[Union[str, None]]
    cpu_ns: NotRequired[Union[int, None]]
    ended_at: NotRequired[Union[str, None]]
    ended_by: NotRequired[Union[str, None]]
    error_class: NotRequired[Union[str, None]]
    error_message: NotRequired[Union[str, None]]
    error_sqlstate: NotRequired[Union[str, None]]
    id: Required[str]
    job_id: NotRequired[Union[str, None]]
    job_run_id: NotRequired[Union[str, None]]
    member_id: Required[str]
    peak_memory_bytes: NotRequired[Union[int, None]]
    phase: Required["QueryPhase"]
    principal_id: NotRequired[Union[str, None]]
    principal_kind: NotRequired[Union[str, None]]
    principal_name: NotRequired[Union[str, None]]
    query_id: Required[str]
    query_tag: NotRequired[Union[str, None]]
    queued_ns: NotRequired[Union[int, None]]
    reported_by: Required[str]
    result_cache_hit: NotRequired[Union[bool, None]]
    rows_read: NotRequired[Union[int, None]]
    rows_written: NotRequired[Union[int, None]]
    session_id: Required[str]
    source: Required[str]
    space_id: NotRequired[Union[str, None]]
    spill_bytes: NotRequired[Union[int, None]]
    started_at: NotRequired[Union[str, None]]
    state: Required[str]
    statement_class: NotRequired[Union[str, None]]
    statement_hidden: Required[bool]
    statement_id: NotRequired[Union[str, None]]
    statement_text: NotRequired[Union[str, None]]
    submitted_at: NotRequired[Union[str, None]]
    task_key: NotRequired[Union[str, None]]
    wall_ns: NotRequired[Union[int, None]]


class RecentItem(TypedDict):
    """One recent item."""

    at: Required[str]
    id: Required[str]
    kind: Required["RecentKind"]
    state: Required[str]


class RecoveredGitFile(TypedDict):
    """A file of the caller that a failed operation had replaced and that was put back under another name."""

    path: Required[str]
    recovered_path: Required[str]


class RecoveryCodes(TypedDict):
    """`POST /api/v1/me/credentials/recovery:regenerate`: the new recovery codes, shown once."""

    recovery_codes: Required[list["Secret"]]


class Redirect(TypedDict):
    """Where the browser goes to sign in with a provider."""

    authorization_url: Required[str]


class RegisteredClient(TypedDict):
    """A registered client (RFC 7591 section 3.2.1). It has no secret: PKCE proves it at each sign-in."""

    client_id: Required["McpClientId"]
    client_name: Required[str]
    grant_types: Required[list[str]]
    redirect_uris: Required[list[str]]
    response_types: Required[list[str]]
    token_endpoint_auth_method: Required[str]


class RenameRequest(TypedDict):
    """`POST /objects/{id}:rename` body: the object's new name, in its schema or another of the same catalog."""

    name: Required[str]
    schema_id: NotRequired[Union[str, None]]


class RepairRun(TypedDict):
    """`POST /runs/{run}:repair`."""

    accept_unfinished: NotRequired[bool]
    tasks: NotRequired[Union[list[str], None]]
    version: NotRequired["RepairVersion"]


class ReportToken(TypedDict):
    """A token a compute reports with, without its text."""

    created_at: Required[str]
    expires_at: NotRequired[Union[str, None]]
    id: Required[str]
    last_used_at: NotRequired[Union[str, None]]


class ReportTokens(TypedDict):
    """The tokens of a compute that were not revoked, the live ones first, and what it reported."""

    items: Required[list["ReportToken"]]
    reports: Required["ReportsSeen"]


class ReportedByCompute(TypedDict):
    """What the engine of a registered compute reported of its own queries."""

    cpu_ns: NotRequired[Union[int, None]]
    id: Required[str]
    name: Required[str]
    queries: Required[int]


class ReportsSeen(TypedDict):
    """What a compute reported so far."""

    gaps: Required[int]
    last_report_at: NotRequired[Union[str, None]]
    lost_bytes: Required[int]
    not_taken_today: Required[int]
    path: Required[str]
    taken_today: Required[int]


class ResetSignIn(TypedDict):
    """`POST /api/v1/org/people/{person}:reset-credentials` and `:reset-second-step`; the body is optional."""

    email_to: NotRequired[str]


class ResolveGitConflict(TypedDict):
    """The settling of one conflict."""

    path: Required[str]
    take: Required["GitTake"]


class ResourceBody(TypedDict):
    """One resolved resource."""

    address: Required[str]
    spec: Required[dict[str, Any]]


class ResourceGroup(TypedDict):
    """A resource group of a compute's engine."""

    clamped: NotRequired[list[str]]
    group_id: Required[str]
    hard_concurrency_limit: Required[int]
    max_queued: Required[int]
    memory_reserved_bytes: NotRequired[Union[int, None]]
    parent_id: Required[str]
    per_query_memory_limit_bytes: NotRequired[Union[int, None]]
    priority: Required[int]
    queued: NotRequired[Union[int, None]]
    running: NotRequired[Union[int, None]]
    scan_bytes_in_window: NotRequired[Union[int, None]]
    scan_quota_bytes: NotRequired[Union[int, None]]
    scan_quota_period_s: NotRequired[Union[int, None]]
    scan_window_resets_at: NotRequired[Union[str, None]]
    scheduling_policy: Required[str]
    scheduling_weight: Required[int]
    soft_memory_limit_bytes: NotRequired[Union[int, None]]
    state: Required[str]
    workload_class: Required[str]


class ResourceGroupList(TypedDict):
    """A page of a compute's resource groups, in the engine's order."""

    items: Required[list["ResourceGroup"]]
    next_page_token: NotRequired[Union[str, None]]


class ResourceRef(TypedDict):
    """A resource: its kind and its id."""

    id: Required[str]
    type: Required[Union[Literal["organization", "workspace", "operation", "person", "service principal", "team", "session", "token", "credential", "agent credential", "MCP client", "proposal", "context item", "connection", "replication slot", "storage credential", "external location", "oidc provider", "grant", "job", "job trigger", "run", "pipeline", "pipeline version", "pipeline run", "catalog", "table", "volume", "file", "file write handle", "webhook", "statement", "result share", "compute", "budget", "saved query", "dashboard", "alert", "backup", "sandbox", "project deployment", "notebook session", "kernel", "project plan", "branch", "trust rule", "tag", "tag assignment", "compute policy", "report token", "backfill", "tag policy", "git copy", "git operation", "access request", "notice"], str]]


class RestoreRequest(TypedDict):
    """`POST /volumes/{vol}/files/{path}:restore`: makes a version's bytes the file's current version again or, with
    `file_id`, brings back a file deleted at the path."""

    file_id: NotRequired["FileId"]
    if_version: Required[str]
    version: Required[str]


class RestoreVersion(TypedDict):
    """`POST …:restore`."""

    note: NotRequired[Union[str, None]]
    number: Required[int]


class ResultColumn(TypedDict):
    """One result column."""

    name: Required[str]
    nullable: Required[bool]
    type: Required[str]


class ResultLimits(TypedDict):
    """The page limits of an answer (the console's, stated in it)."""

    bytes: Required[int]
    rows: Required[int]


class ResultPage(TypedDict):
    """One JSON page of a result. Its `Debug` leaves the rows out."""

    columns: Required[list["ResultColumn"]]
    limits: Required["ResultLimits"]
    next_page_token: NotRequired[str]
    oversized_row: NotRequired[bool]
    rows: Required[list[list[Any]]]


class ResultShare(TypedDict):
    """A shared result."""

    bytes: NotRequired[int]
    columns: NotRequired[list["ResultColumn"]]
    created_at: Required[str]
    end_reason: NotRequired[str]
    ended_at: NotRequired[str]
    ends_at: Required[str]
    id: Required[str]
    people: NotRequired[list["PrincipalRef"]]
    ran_at: Required[str]
    row_count: NotRequired[int]
    shared_by: Required["PrincipalRef"]
    state: Required["ResultShareState"]
    statement_id: NotRequired[str]
    title: Required[str]


class ResultSharePage(TypedDict):
    """One page of result shares."""

    items: Required[list["ResultShare"]]
    next_page_token: NotRequired["PageToken"]
    sharing_enabled: Required[bool]


class RoleBinding(TypedDict):
    """One principal's roles in a scope."""

    id: Required[str]
    name: Required[str]
    principal: Required["PrincipalRef"]
    roles: Required[list["Role"]]


class Roles(TypedDict):
    """The body of `PUT …/role-bindings/{principal}`."""

    roles: Required[list[Literal["viewer", "operator", "admin", "org_admin"]]]


class RotateConnection(TypedDict):
    """The new password."""

    value: Required["Secret"]


class RotationStarted(Operation):
    """A rotation that began."""

    shared_with: Required[list[str]]


class RuleCoverage(TypedDict):
    """How many failures the rules explained, by week."""

    checked_at: Required[str]
    kept_days: NotRequired[Union[int, None]]
    unexplained_classes: Required[list["FailureCount"]]
    weeks: Required[list["CoverageWeek"]]


class Run(TypedDict):
    """A run as the API answers it. States, reasons and kinds cross as text: a value of a newer release reads as
    `unknown`."""

    actor: NotRequired[Union["JobPrincipal", None]]
    cost: NotRequired[Union[int, None]]
    currency: NotRequired[Union[str, None]]
    ended_at: NotRequired[Union[str, None]]
    fire_time: NotRequired[Union[str, None]]
    first_job_version: NotRequired[Union[int, None]]
    id: Required[str]
    job_id: Required[str]
    job_name: Required[str]
    job_version: NotRequired[Union[int, None]]
    parameters: Required[dict[str, str]]
    queued_at: Required[str]
    repair_pass: Required[int]
    started_at: NotRequired[Union[str, None]]
    state: Required[str]
    trigger_kind: Required[str]
    trigger_ref: NotRequired[Union["TriggerRef", None]]
    wait_reason: NotRequired[Union[str, None]]


class RunBrief(TypedDict):
    """A run in [`Job::recent_runs`] and [`Job::last_ended_run`]."""

    ended_at: NotRequired[Union[str, None]]
    id: Required[str]
    queued_at: Required[str]
    state: Required[str]


class RunDashboard(TypedDict):
    """`POST /dashboards/{dashboard}:run`: one statement a panel, each run as the caller."""

    only_running: NotRequired[bool]
    panels: NotRequired[Union[list[str], None]]
    time_range: NotRequired[Union[str, None]]
    variables: NotRequired[dict[str, str]]
    version: NotRequired[Union[int, None]]


class RunEvent(TypedDict):
    """One move in `GET /runs/{run}/events`, the run's timeline."""

    at: Required[str]
    detail: Required[dict[str, Any]]
    id: Required[str]
    kind: Required[str]
    seq: Required[int]


class RunJob(TypedDict):
    """`POST /jobs/{job}:run`."""

    parameters: NotRequired[dict[str, str]]


class RunPipeline(TypedDict):
    """Starts a run."""

    confirm_data_loss: NotRequired[list[str]]
    datasets: NotRequired[list[str]]
    full_refresh: NotRequired[list[str]]
    include_downstream: NotRequired[bool]
    reason: NotRequired[Union[str, None]]


class RunRequest(TypedDict):
    """`POST /statements`'s body. Its `Debug` leaves the text out."""

    catalog: NotRequired[Union[str, None]]
    compute: Required[str]
    parameters: NotRequired[Union[dict[str, Any], None]]
    positional_parameters: NotRequired[Union[list[Any], None]]
    query_tag: NotRequired[Union[str, None]]
    read_only: NotRequired[bool]
    schema: NotRequired[Union[str, None]]
    text: Required[str]
    wait_timeout: NotRequired[Union[int, None]]


class Sandbox(TypedDict):
    """One sandbox: an isolated place where a person's code runs."""

    compute_id: NotRequired[Union[str, None]]
    cpu_millis: Required[int]
    created_at: Required[str]
    disk_bytes: Required[int]
    end: NotRequired[Union["SandboxEnd", None]]
    finished_at: NotRequired[Union[str, None]]
    id: Required[str]
    last_activity_at: NotRequired[Union[str, None]]
    memory_bytes: Required[int]
    owner: Required["SandboxPrincipal"]
    problem: NotRequired[Union["SandboxTrouble", None]]
    profile: Required[str]
    requested_by: Required["SandboxFor"]
    state: Required[str]
    state_since: Required[str]
    stop_reason: NotRequired[Union[str, None]]


class SandboxEnd(TypedDict):
    """How a sandbox's code ended."""

    kind: Required[str]
    value: NotRequired[Union[int, None]]


class SandboxFor(TypedDict):
    """What a sandbox was made for."""

    attempt: NotRequired[Union[int, None]]
    job_id: NotRequired[Union[str, None]]
    kind: Required[str]
    repair_pass: NotRequired[Union[int, None]]
    run_id: NotRequired[Union[str, None]]
    session_id: NotRequired[Union[str, None]]
    task: NotRequired[Union[str, None]]


class SandboxList(TypedDict):
    """One page of a workspace's sandboxes."""

    items: Required[list["Sandbox"]]
    next_page_token: NotRequired[Union[str, None]]


class SandboxPrincipal(TypedDict):
    """Whose rights a sandbox's code has."""

    id: Required[str]
    kind: Required[str]
    name: NotRequired[Union[str, None]]


SandboxTrouble = TypedDict(
    "SandboxTrouble",
    {
        "class": "Required[str]",
        "message": "Required[str]",
    },
)


class SavedQuery(TypedDict):
    """A saved query definition."""

    compute: NotRequired[Union[str, None]]
    description: NotRequired[str]
    parameters: NotRequired[list["Parameter"]]
    sql: Required[str]
    title: Required[str]
    version: Required[int]


class SavedQueryObject(TypedDict):
    created_at: Required[str]
    created_by: Required["ObjectAuthor"]
    document: Required[dict[str, Any]]
    id: Required[str]
    name: Required[str]
    privileges: Required[list["ObjectPrivilege"]]
    updated_at: Required[str]
    version: Required[int]


class SavedQueryVersion(TypedDict):
    author: Required["ObjectAuthor"]
    document: Required[dict[str, Any]]
    id: Required[str]
    note: NotRequired[Union[str, None]]
    number: Required[int]
    saved_at: Required[str]


class SchemaCreate(TypedDict):
    """`POST /catalogs/{cat}/schemas` body: a new schema."""

    comment: NotRequired[Union[str, None]]
    name: Required[str]


class SchemaItem(TypedDict):
    """`GET /catalogs/{cat}/schemas` item."""

    catalog_id: Required[str]
    comment: NotRequired[Union[str, None]]
    created_at: Required[str]
    id: Required[str]
    name: Required[str]
    owner: Required[str]
    personal_of: NotRequired[Union[str, None]]
    version: Required[int]


class SearchAnswer(TypedDict):
    """`GET /search?q=` answer: the visible securables whose name matches, at most `page_size` of them. No visible match is
    an empty list, whether or not there is one the caller may not see."""

    items: Required[list["LookupItem"]]
    more: Required[bool]


class SecretCreate(TypedDict):
    """`POST /secrets` body: a new secret and its first value. The console and the CLI send it; SQL from a console
    cell is refused, as the value would sit in the query history."""

    comment: NotRequired[Union[str, None]]
    host: NotRequired[Union[str, None]]
    kind: NotRequired[Literal["generic", "git_credential"]]
    name: Required[str]
    schema_id: Required[str]
    value: Required["Secret"]


class SecretItem(TypedDict):
    """`GET /secrets` item and the answer of the writes: a secret's facts, **never its value**."""

    comment: NotRequired[Union[str, None]]
    created_at: Required[str]
    current_version: Required[int]
    full_name: Required[str]
    host: NotRequired[Union[str, None]]
    id: Required[str]
    kind: Required["SecretKind"]
    name: Required[str]
    owner: Required[str]
    rotated_at: NotRequired[Union[str, None]]
    schema_id: Required[str]
    updated_at: Required[str]
    version: Required[int]


class SecretPatch(TypedDict):
    """`PATCH /secrets/{id}` body: a JSON merge patch of the comment only; takes `If-Match`. The kind and the host are
    never changed here: read the body with [`SecretPatch::read`], which refuses them with
    [`SECRET_BINDING_FIXED`] before any other field."""

    comment: NotRequired[Union[str, None]]


class SecretRotate(TypedDict):
    """`POST /secrets/{id}:rotate` body: a new value, and with it, only here, a new kind or host."""

    host: NotRequired[Union[str, None]]
    kind: NotRequired[Union[Literal["generic", "git_credential"], None]]
    value: Required["Secret"]


class ServicePrincipal(TypedDict):
    """A service principal."""

    created_at: Required[str]
    deactivated: Required[bool]
    id: Required["ServicePrincipalId"]
    name: Required[str]
    version: Required[int]


class Session(TypedDict):
    """A session as the security page lists it."""

    address: Required[str]
    client: Required[str]
    created_at: Required[str]
    current: Required[bool]
    expires_at: Required[str]
    id: Required["SessionId"]
    last_seen_at: Required[str]


class SessionPrincipal(TypedDict):
    """Who a session runs as."""

    agent: Required[bool]
    id: Required[str]
    kind: Required[str]
    name: Required[str]


class SetPipelineTriggers(TypedDict):
    """Replaces the triggers of a pipeline."""

    triggers: Required[list["PipelineTrigger"]]


class Setting(TypedDict):
    """A setting of the organization or of a workspace (`org_settings`, `workspace_settings`). The keys are a closed
    list in code; a key not on it is `404`."""

    key: Required[str]
    set_at: Required[str]
    value: Required[Any]
    version: Required[int]


class SettingValue(TypedDict):
    """The body of a setting's `PUT`."""

    value: Required[Any]


class Setup(TypedDict):
    """`POST /api/v1/auth/setup`: the setup link's code makes the first person."""

    code: Required["Secret"]
    email: Required[str]
    name: Required[str]
    organization: NotRequired[Union[str, None]]
    password: Required[str]


class SetupLink(TypedDict):
    """`GET /api/v1/auth/setup/{code}`: what the setup page shows before the form is sent. An unknown, used or
    expired code is one `404` (the code is the secret)."""

    expires_at: Required[str]
    host: Required[str]
    kind: Required["SetupLinkKind"]
    version: Required[str]


class Shared(TypedDict):
    """One row of the shared lists."""

    expires_at: NotRequired[str]
    granted_at: Required[str]
    granted_by: Required["PrincipalRef"]
    grantee: Required["PrincipalRef"]
    id: Required["GrantId"]
    kind: Required[str]
    name: Required[str]
    object: Required[str]
    verb: Required[str]


class SharedPage(TypedDict):
    """One page of `GET …/shared`: the objects shared with the caller, only those the caller may see."""

    items: Required[list["Shared"]]
    next_page_token: NotRequired["PageToken"]
    truncated: NotRequired[bool]


class SignIn(TypedDict):
    """The answer of a sign-in step."""

    second_steps: NotRequired[list["SecondStepKind"]]
    state: Required["SignInState"]


class SignInMethods(TypedDict):
    """What the sign-in page offers (`GET /api/v1/auth/methods`). An unknown host label answers the default set."""

    authenticator_app: Required[bool]
    device: Required[bool]
    oidc: Required[list["OidcChoice"]]
    passkey: Required[bool]
    password: Required[bool]


SizeAdvice = TypedDict(
    "SizeAdvice",
    {
        "currency": "NotRequired[Union[str, None]]",
        "from": "Required[str]",
        "items": "Required[list[\"ComputeSizeAdvice\"]]",
        "to": "Required[str]",
    },
)


class SizeFigures(TypedDict):
    """The figures behind an advice."""

    busiest_minute_cpu_ms: NotRequired[Union[int, None]]
    days_short_of_memory: Required[int]
    days_with_queries: Required[int]
    out_of_memory_aborts: Required[int]
    peak_memory_bytes: NotRequired[Union[int, None]]
    queries: Required[int]
    spilled_queries: Required[int]


class StartBackfill(TypedDict):
    """What `POST /jobs/{job}:backfill` takes."""

    dry_run: NotRequired[bool]
    end: Required[Union[str, None]]
    max_concurrency: NotRequired[int]
    skip_succeeded: NotRequired[bool]
    start: Required[Union[str, None]]
    step: NotRequired[str]


class StartWaiting(TypedDict):
    """`start_waiting`: why a member's start has not been accepted yet, as the compute's event says it."""

    message: Required[str]
    reason: Required[str]
    since: Required[str]


class StartedGitCopy(TypedDict):
    """A new copy and the clone that fills it."""

    id: Required[str]
    operation: Required["GitOperation"]


class StatementBody(TypedDict):
    """A statement as the routes answer it."""

    compute: Required[str]
    error: NotRequired["StatementFailure"]
    finished_at: NotRequired[str]
    id: Required[str]
    row_count: NotRequired[int]
    started_at: NotRequired[str]
    state: Required["WireState"]
    stopped_by_budget: NotRequired["StoppedByBudget"]
    submitted_at: Required[str]


StatementFailure = TypedDict(
    "StatementFailure",
    {
        "class": "Required[str]",
        "message": "Required[str]",
        "position": "NotRequired[\"StatementPosition\"]",
        "sqlstate": "NotRequired[str]",
    },
)


class StatementPosition(TypedDict):
    """Where in a statement's text its error is: 0-based offsets into the UTF-8 bytes of the text sent. Never empty
    (`start <= stop`)."""

    start: Required[int]
    stop: Required[int]


class StatementToken(TypedDict):
    """The page's statement token for one compute (HQ14-1): its audience is the compute's own, it lives 10 minutes and
    is held in memory only."""

    compute: Required[str]
    endpoint: Required[str]
    expires_at: Required[str]
    token: Required["Secret"]


class StatementsCapability(TypedDict):
    """`statements`: the compute's statement surface, as a page reads it before it mints a statement token."""

    available: Required[bool]
    reason: NotRequired[Union["StatementsUnavailable", None]]


class StatsItem(TypedDict):
    """One commit of a [`TableStats`]: the numbers its snapshot's summary gave, each `null` when it gave none."""

    added_records: NotRequired[Union[int, None]]
    committed_at: Required[str]
    deleted_records: NotRequired[Union[int, None]]
    id: Required[int]
    inconsistent: Required[bool]
    moved: NotRequired[Union[str, None]]
    operation: NotRequired[Union[str, None]]
    snapshot_id: Required[str]
    total_bytes: NotRequired[Union[int, None]]
    total_data_files: NotRequired[Union[int, None]]
    total_delete_files: NotRequired[Union[int, None]]
    total_equality_deletes: NotRequired[Union[int, None]]
    total_position_deletes: NotRequired[Union[int, None]]
    total_records: NotRequired[Union[int, None]]


class StoppedByBudget(TypedDict):
    """The budget that stopped a statement. The person may have no right to read budgets, so this is all they learn."""

    month: Required[str]
    name: Required[str]


class StoppedRuns(TypedDict):
    """What a stop asked for."""

    cancelled: NotRequired[str]
    stopping: NotRequired[str]


class StorageCredential(TypedDict):
    """A storage credential."""

    cloud: Required[str]
    created_at: Required[str]
    id: Required["StorageCredentialId"]
    identity: NotRequired[Union["StorageIdentity", None]]
    name: Required[str]
    owner: Required[str]
    version: Required[int]


class StorageIdentity(TypedDict):
    """The cloud identity that a storage credential names. It holds no key."""

    role_arn: Required[str]


class SuffixBody(TypedDict):
    """The answer of [`MAKE_SUFFIX`]."""

    suffix: Required[str]


class SuspendAgent(TypedDict):
    """`POST /org/agents/{agent}:suspend`."""

    reason: NotRequired[str]


class SwitchNotebookCompute(TypedDict):
    """Moves a session to another compute."""

    compute: Required[str]


class SystemHealthBody(TypedDict):
    """The answer of `GET /api/v1/org/system/health`."""

    checked_at: Required[str]
    parts: Required[list["PartReport"]]
    state: Required["HealthState"]
    version: Required["VersionFacts"]


class TableHealth(TypedDict):
    """`GET /tables/{id}/health` answer: the health of the whole table, from the numbers of its last commit, its metadata
    file and its manifest list. No data file is read."""

    checks: Required[list["HealthCheck"]]
    committed_at: NotRequired[Union[str, None]]
    data_files: NotRequired[Union[int, None]]
    delete_files: NotRequired[Union[int, None]]
    grade: NotRequired[Union["HealthGrade", None]]
    manifests: NotRequired[Union[int, None]]
    score: NotRequired[Union[int, None]]
    snapshot_id: NotRequired[Union[str, None]]
    snapshots: NotRequired[Union[int, None]]
    total_bytes: NotRequired[Union[int, None]]


class TableLoadRequest(TypedDict):
    """What to load, and where to."""

    columns: NotRequired[Union[list["LoadColumn"], None]]
    compute: Required[str]
    format: Required["LoadFormat"]
    mode: Required["LoadMode"]
    source: Required["LoadSourceFile"]
    target: NotRequired[Union["LoadTarget", None]]


class TableStats(TypedDict):
    """`GET /tables/{id}/stats` answer: the table's statistics trend, newest commit first, and whether it is muted."""

    items: Required[list["StatsItem"]]
    muted_at: NotRequired[Union[str, None]]
    next_page_token: NotRequired[Union["PageToken", None]]


class Tag(TypedDict):
    """A governed tag."""

    allowed_values: Required[list[str]]
    created_at: Required[str]
    created_by: Required["PrincipalRef"]
    description: NotRequired[str]
    id: Required[str]
    key: Required[str]
    owner: Required["PrincipalRef"]
    updated_at: Required[str]
    version: Required[int]


class TagAssignment(TypedDict):
    """A tag on an object or one of its columns."""

    assigned_at: Required[str]
    assigned_by: Required["PrincipalRef"]
    column: NotRequired[str]
    id: Required["TagAssignmentId"]
    key: Required[str]
    name: NotRequired[str]
    object: Required[str]
    tag: Required[str]
    value: NotRequired[str]


class TagAssignmentBody(TypedDict):
    """The body of `PUT /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}`."""

    column: NotRequired[str]
    value: NotRequired[str]


class TagAssignmentPage(TypedDict):
    """One page of `GET /api/v1/w/{ws}/tags/{tag}/assignments`: only the objects the caller sees."""

    items: Required[list["TagAssignment"]]
    next_page_token: NotRequired["PageToken"]
    truncated: NotRequired[bool]


class TagPatch(TypedDict):
    """The body of `PATCH /api/v1/w/{ws}/tags/{tag}`: the fields to change; an absent one is kept."""

    allowed_values: NotRequired[list[str]]
    description: NotRequired[str]


class TagPolicy(TypedDict):
    """A policy of a tag: what a compute shows of what carries it."""

    created_at: Required[str]
    created_by: Required["PrincipalRef"]
    except_teams: Required[list["PrincipalRef"]]
    expression: Required[str]
    id: Required["TagPolicyId"]
    key: Required[str]
    kind: Required["TagPolicyKind"]
    tag: Required[str]
    value: NotRequired[str]


class TaskOutput(TypedDict):
    """The output of one attempt of a task."""

    attempt: Required[int]
    bytes: Required[int]
    columns: NotRequired[Union[list["CapturedColumn"], None]]
    reason: NotRequired[Union[str, None]]
    repair_pass: Required[int]
    row_count: Required[int]
    rows: NotRequired[Union[list[list[Any]], None]]
    state: Required["OutputState"]
    truncated: Required[bool]


class TasksOfRun(TypedDict):
    """The tasks of one run."""

    run_id: Required[str]
    tasks: Required[list["Attempt"]]


class TasksOfRuns(TypedDict):
    """The answer of [`LIST_TASKS_OF_RUNS`]."""

    items: Required[list["TasksOfRun"]]


class Team(TypedDict):
    """A team."""

    created_at: Required[str]
    id: Required["TeamId"]
    member_count: Required[int]
    name: Required[str]
    version: Required[int]
    workspaces: Required[list["WorkspaceRole"]]


class TeamRef(TypedDict):
    """A team as a person's row names it."""

    id: Required["TeamId"]
    name: Required[str]


class TestConnection(TypedDict):
    """What to test in place of what is saved. Nothing of it is saved."""

    options: NotRequired[Union["ConnectionOptions", None]]
    secret_refs: NotRequired[Union[dict[str, Union[str, None]], None]]


class Token(TypedDict):
    """A token as a list shows it: never its secret."""

    created_at: Required[str]
    expires_at: NotRequired[str]
    id: Required["TokenId"]
    kind: Required["TokenKind"]
    last_used_at: NotRequired[str]
    last_used_client: NotRequired[str]
    name: Required[str]
    prefix: Required[str]
    scope: Required["TokenScope"]
    workspaces: Required[list["WorkspaceId"]]


class TokenRequest(TypedDict):
    """`POST /api/v1/auth/token`: the CLI redeems a device code or an authorization code, or a pipeline exchanges an
    outside token for a service principal's token (RFC 8693)."""

    actor_token: NotRequired["Secret"]
    audience: NotRequired[str]
    client_id: NotRequired[str]
    code: NotRequired["Secret"]
    code_verifier: NotRequired["Secret"]
    device_code: NotRequired["Secret"]
    grant_type: Required["GrantType"]
    redirect_uri: NotRequired[str]
    requested_token_type: NotRequired[str]
    scope: NotRequired[str]
    subject_token: NotRequired["Secret"]
    subject_token_type: NotRequired[str]


class TotpConfirm(TypedDict):
    """`…/totp:finish`: one code from the app."""

    challenge_id: Required[str]
    code: Required["Secret"]


class TotpEnrolment(TypedDict):
    """A one-time code app being enrolled: the secret is shown once."""

    challenge_id: Required[str]
    secret: Required["Secret"]
    uri: Required["Secret"]


class TransferAgent(TypedDict):
    """`POST /org/agents/{agent}:transfer`."""

    owner: Required["AgentOwner"]


class TransferPipeline(TypedDict):
    """Gives a pipeline to another owner.

    The platform cannot change the owner in the engine yet: an engine that has the pipeline under its former owner
    refuses its runs with `KRISHIV_PIPELINE_OWNER_DIFFERS`."""

    owner: Required[str]


class TriggerRef(TypedDict):
    """What an event trigger's run was started for: the ended runs, or the files. What came while the run had not
    started joined it."""

    before: NotRequired[Union[str, None]]
    file_count: NotRequired[int]
    files: NotRequired[list[str]]
    more: Required[int]
    runs: Required[list[str]]


class TrustRule(TypedDict):
    """A trust rule as a list shows it."""

    claims: Required[dict[str, str]]
    created_at: Required[str]
    created_by: Required["PrincipalRef"]
    expires_at: NotRequired[str]
    id: Required["TrustRuleId"]
    issuer: Required[str]
    keys_pasted: Required[bool]
    last_used_at: NotRequired[str]
    provider: Required["TrustProvider"]
    scope: Required["TokenScope"]
    token_minutes: Required[int]
    workspaces: Required[list["WorkspaceId"]]


class UndropAnswer(TypedDict):
    """`POST /{catalogs|schemas|objects}/{id}:undrop` answer: what came back."""

    expired_children: Required[int]
    full_name: Required[str]
    grants: Required[int]
    id: Required[str]
    kind: Required["SecurableKind"]
    restored_children: Required[int]
    version: Required[int]


class UndropRequest(TypedDict):
    """`POST /{catalogs|schemas|objects}/{id}:undrop` body."""

    as_name: NotRequired[Union[str, None]]


class UpdateAlert(TypedDict):
    """`PATCH /alerts/{alert}`."""

    document: NotRequired[Union["Alert", None]]
    enabled: NotRequired[Union[bool, None]]
    note: NotRequired[Union[str, None]]
    saved_query_version: NotRequired[Union[int, None]]


class UpdateConnection(TypedDict):
    """Changes to a connection. What is not given stays."""

    name: NotRequired[Union[str, None]]
    options: NotRequired[Union["ConnectionOptions", None]]
    secret_refs: NotRequired[Union[dict[str, Union[str, None]], None]]


class UpdateDashboard(TypedDict):
    document: Required["Dashboard"]
    note: NotRequired[Union[str, None]]


class UpdateExternalLocation(TypedDict):
    """Changes to an external location. What is not given stays."""

    credential_id: NotRequired[Union["StorageCredentialId", None]]
    name: NotRequired[Union[str, None]]
    read_only: NotRequired[Union[bool, None]]
    url: NotRequired[Union[str, None]]


class UpdateSavedQuery(TypedDict):
    document: Required["SavedQuery"]
    note: NotRequired[Union[str, None]]


class UpdateStorageCredential(TypedDict):
    """Changes to a storage credential. What is not given stays."""

    identity: NotRequired[Union["StorageIdentity", None]]
    name: NotRequired[Union[str, None]]


class UploadAnswer(TypedDict):
    """The answer to `files:upload`: `201`."""

    expires_at: Required[str]
    file_id: Required["FileId"]
    handle: Required["FileWriteHandleId"]
    parts: Required[list["UploadPartUrl"]]


class UploadPart(TypedDict):
    """One declared part of an upload."""

    number: Required[int]
    sha256: Required[str]
    size: Required[int]


class UploadPartUrl(TypedDict):
    """A part's URL: `PUT` the part's bytes there with exactly `headers`."""

    headers: Required[list[list[str]]]
    number: Required[int]
    url: Required[str]


class UploadRequest(TypedDict):
    """`POST /volumes/{vol}/files:upload`. `Idempotency-Key` is optional and the start does not replay under it: a retry starts a second upload (the first is aborted by housekeeping after 24 hours), and the same key with another request is not refused."""

    if_version: NotRequired[str]
    parts: Required[list["UploadPart"]]
    path: Required[str]
    size: Required[int]


class UploadState(TypedDict):
    """The answer to `GET /volumes/{vol}/uploads/{handle}`: an open upload as a client that lost its state goes on with
    it. It sends the `missing` parts, then calls `:complete` with their `ETag`s and the ones in `stored`."""

    expires_at: Required[str]
    file_id: Required["FileId"]
    handle: Required["FileWriteHandleId"]
    missing: Required[list["UploadPartUrl"]]
    parts: Required[list["UploadPart"]]
    path: Required[str]
    stored: Required[list["CompletedPart"]]


UsageBody = TypedDict(
    "UsageBody",
    {
        "basis": "Required[\"UsageBasis\"]",
        "compute_hours": "NotRequired[Union[float, None]]",
        "core_hours": "NotRequired[Union[float, None]]",
        "cores_missing_sizes": "Required[list[str]]",
        "cost": "NotRequired[Union[int, None]]",
        "cost_missing_sizes": "Required[list[str]]",
        "currency": "NotRequired[Union[str, None]]",
        "from": "Required[str]",
        "group_by": "Required[list[str]]",
        "groups": "Required[list[\"Group\"]]",
        "idle_basis": "Required[\"IdleBasis\"]",
        "is_final": "Required[bool]",
        "job_attribution": "Required[\"JobAttribution\"]",
        "not_metered_computes": "Required[list[\"NotMetered\"]]",
        "other_keys": "Required[list[str]]",
        "reported_by_computes": "Required[list[\"ReportedByCompute\"]]",
        "scope": "Required[\"UsageScope\"]",
        "to": "Required[str]",
        "totals": "Required[\"Figures\"]",
        "truncated": "Required[bool]",
        "wall_share": "NotRequired[Union[float, None]]",
        "workspace_id": "Required[str]",
    },
)


class UsageForecast(TypedDict):
    """What the present month has cost and is expected to cost."""

    cost_missing_sizes: Required[list[str]]
    currency: NotRequired[Union[str, None]]
    expected: NotRequired[Union[int, None]]
    month: Required[str]
    pace_days: NotRequired[Union[int, None]]
    reason: NotRequired[Union["NoForecast", None]]
    spent: NotRequired[Union[int, None]]


class Variable(TypedDict):
    """A dashboard variable: a named value the panels' queries take as a parameter."""

    default: NotRequired[Union[str, None]]
    kind: Required["VariableKind"]
    label: Required[str]
    name: Required[str]


class VariableKindList(TypedDict):
    """One of a fixed list."""

    type: Required[Literal["list"]]
    values: Required[list[str]]


class VariableKindQuery(TypedDict):
    """One of the values of the first column a saved query returns (run as the viewer)."""

    saved_query: Required[str]
    type: Required[Literal["query"]]


class VariableKindText(TypedDict):
    """Free text."""

    type: Required[Literal["text"]]


class VersionFacts(TypedDict):
    """The install's version: facts, no state (the open edition has no update check)."""

    oldest_release: NotRequired[Union[str, None]]
    platform: Required[str]
    release: Required[str]
    schema_release: NotRequired[Union[str, None]]


class VersionInfo(TypedDict):
    """The body of `GET /api/v1/version`."""

    api: Required[str]
    deprecated: Required[list["Deprecated"]]
    platform: Required[str]


class VizBar(TypedDict):
    """Bars, one per category."""

    type: Required[Literal["bar"]]
    x: Required[str]
    y: Required[list[str]]


class VizLine(TypedDict):
    """A time series."""

    type: Required[Literal["line"]]
    x: Required[str]
    y: Required[list[str]]


class VizNumber(TypedDict):
    """One number, with its change against the previous period when the query returns two rows."""

    type: Required[Literal["number"]]
    value: Required[str]


class VizTable(TypedDict):
    """The rows as a table."""

    type: Required[Literal["table"]]


class VizText(TypedDict):
    """Text in Markdown (for a panel whose source is `none`)."""

    markdown: Required[str]
    type: Required[Literal["text"]]


class VolumeCreate(TypedDict):
    """`POST /schemas/{sch}/volumes` body: a new managed volume."""

    comment: NotRequired[Union[str, None]]
    name: Required[str]
    versions: NotRequired[bool]


class WatchCdcSlot(TypedDict):
    """A slot to watch."""

    slot_name: Required[str]


class WebhookChange(TypedDict):
    """The body of a change; a field left out is kept."""

    events: NotRequired[Union[list[str], None]]
    name: NotRequired[Union[str, None]]
    owner: NotRequired[Union[str, None]]
    state: NotRequired[Union[str, None]]
    url: NotRequired[Union[str, None]]


class WebhookDelivery(TypedDict):
    """One attempt to send an event."""

    at: Required[str]
    attempt: Required[int]
    duration_ms: Required[int]
    event_id: Required[str]
    status: NotRequired[Union[int, None]]


class Workspace(TypedDict):
    """A workspace."""

    created_at: Required[str]
    deleted_at: NotRequired[str]
    endpoint_label: Required[str]
    id: Required["WorkspaceId"]
    name: Required[str]
    purge_at: NotRequired[str]
    state: Required["WorkspaceState"]
    version: Required[int]


class WorkspaceAuditDigest(TypedDict):
    """A workspace's digest."""

    row_count: Required[int]
    sha256: Required[str]
    workspace_id: Required[str]


class WorkspaceFlags(TypedDict):
    """The flags' values in a workspace."""

    flags: Required[dict[str, "FlagValue"]]


class WorkspaceNamed(TypedDict):
    """The body that makes or renames a workspace: the same wire shape as the other name bodies (one `name`), with the
    workspace name's rules in its schema (`tenancy.md` section 3: rule 1's form, never the form of an id, not a reserved name in any case)."""

    name: Required[str]


class WorkspaceQuota(TypedDict):
    """One holder's quota in a workspace, or the workspace's default."""

    holder: Required[str]
    holder_kind: Required[Union[str, None]]
    in_use: Required[Union[int, None]]
    limit: Required[Union[int, None]]
    quota: Required[str]
    state: Required[Union[str, None]]
    unit: Required[str]
    version: Required[int]


class WorkspaceQuotaValue(TypedDict):
    """The body that sets a holder's limit, or the default."""

    limit: Required[Union[int, None]]


class WorkspaceQuotas(TypedDict):
    """The quotas of a workspace that the caller sees."""

    quotas: Required[list["WorkspaceQuota"]]


class WorkspaceRole(TypedDict):
    """A workspace as a person's row names it, with the person's role there."""

    id: Required["WorkspaceId"]
    name: Required[str]
    role: Required[str]


class WriteContextItem(TypedDict):
    """`POST /w/{ws}/context`, and `PUT /w/{ws}/context/{item}` with `If-Match`: the whole item."""

    document: Required[dict[str, Any]]
    name: Required[str]
    published: NotRequired[bool]
    source: Required[str]
    tables: NotRequired[list["TableId"]]

AccessRequestState: TypeAlias = Union[Literal["open", "approved", "declined", "withdrawn"], str]

AgentCredentialId: TypeAlias = str

AgentOwnerKind: TypeAlias = Literal["person", "team"]

AgentState: TypeAlias = Union[Literal["active", "suspended"], str]

AlertKind: TypeAlias = Union[Literal["threshold", "forecast", "anomaly", "incomplete"], str]

AttentionKind: TypeAlias = Union[Literal["system", "single_administrator", "needs_reset", "invitations_expired", "invitations_expiring"], str]

BackupId: TypeAlias = str

BackupReason: TypeAlias = Union[Literal["target_unreachable", "target_refused", "dump_failed", "disk_full", "interrupted", "timeout"], str]

BackupState: TypeAlias = Union[Literal["queued", "running", "complete", "failed"], str]

BackupTrigger: TypeAlias = Union[Literal["schedule", "manual", "upgrade"], str]

BranchScopeWord: TypeAlias = Union[Literal["workspace", "table"], str]

BranchStateWord: TypeAlias = Union[Literal["live", "discarding"], str]

BudgetPeriod: TypeAlias = Union[Literal["hour", "day"], str]

BudgetScope: TypeAlias = dict[str, Any]

BudgetScopeKind: TypeAlias = Literal["workspace", "team", "compute", "job", "tag"]

BudgetState: TypeAlias = Union[Literal["ok", "incomplete"], str]

BudgetUnit: TypeAlias = Union[Literal["core_hours", "cost"], str]

CertificationStatus: TypeAlias = Union[Literal["certified", "deprecated"], str]

ChangeKind: TypeAlias = Union[Literal["added", "removed", "changed", "moved"], str]

ClosedReason: TypeAlias = Union[Literal["role", "phase"], str]

ComputeId: TypeAlias = str

ComputeMode: TypeAlias = Union[Literal["auto", "fixed"], str]

Condition: TypeAlias = Union["ConditionAnyRows", "ConditionThreshold"]

ConnectionId: TypeAlias = str

ConnectorFieldType: TypeAlias = Union[Literal["host", "text", "integer", "choice", "boolean", "servers"], str]

ContextDocument: TypeAlias = dict[str, Any]

ContextItemId: TypeAlias = str

CredentialId: TypeAlias = str

CredentialKind: TypeAlias = Union[Literal["password", "passkey", "totp", "recovery"], str]

CredentialsMode: TypeAlias = Literal["read", "write_files", "delete_files"]

CurrentPipelineTrigger: TypeAlias = dict[str, Any]

DatasetClass: TypeAlias = Union[Literal["unchanged", "options_changed", "format_changed", "added", "removed", "definition_changed", "key_changed"], str]

DatasetKind: TypeAlias = Union[Literal["materialized_view", "streaming_table", "sink", "temporary_view"], str]

Decision: TypeAlias = Union[Literal["keep", "full_refresh"], str]

Edition: TypeAlias = Union[Literal["open", "enterprise", "cloud"], str]

EmailOutcome: TypeAlias = Union[Literal["sent", "failed", "not_configured", "not_requested"], str]

EmailReason: TypeAlias = Union[Literal["unresolved", "address_refused", "connect", "tls", "sign_in", "sender_refused", "recipient_refused", "message_refused", "timeout", "daily_limit", "settings_refused", "settings_unreadable", "protocol"], str]

Encryption: TypeAlias = Union[Literal["tls", "starttls", "none"], str]

EndpointsNote: TypeAlias = Union[Literal["not_published", "loopback_only", "no_client_address", "not_registered"], str]

Enforcement: TypeAlias = Union[Literal["locked", "session_default", "pending", "not_applicable"], str]

ErrorCode: TypeAlias = Union[Literal["invalid_request", "unauthenticated", "permission_denied", "quota_exceeded", "not_found", "conflict", "idempotency_mismatch", "rate_limited", "not_ready", "unavailable", "internal"], str]

ErrorDetails: TypeAlias = Union[list["FieldProblem"], dict[str, Any]]

ExternalLocationId: TypeAlias = str

FileId: TypeAlias = str

FileWriteHandleId: TypeAlias = str

FlagValue: TypeAlias = Union[bool, str]

GitTake: TypeAlias = Literal["mine", "theirs", "edited"]

GrantId: TypeAlias = str

GrantSource: TypeAlias = Union[Union[Literal["direct"], str], dict[str, Any]]

GrantType: TypeAlias = Literal["device_code", "authorization_code", "urn:ietf:params:oauth:grant-type:token-exchange"]

GrantWarningCode: TypeAlias = Union[Literal["parent_not_visible", "already_inherited"], str]

HandoverState: TypeAlias = Union[Literal["handing_over"], str]

HealthCheckKind: TypeAlias = Union[Literal["small_files", "many_files", "delete_files", "snapshots", "manifests", "orphan_files"], str]

HealthGrade: TypeAlias = Union[Literal["A", "B", "C", "D", "F"], str]

HealthLevel: TypeAlias = Union[Literal["ok", "warning", "critical", "unknown"], str]

HealthState: TypeAlias = Union[Literal["ok", "attention", "failing", "unavailable"], str]

HealthUnknown: TypeAlias = Union[Literal["not_recorded", "inconsistent", "unreadable", "not_measured"], str]

IdleBasis: TypeAlias = Union[Literal["inferred"], str]

InvitationPurpose: TypeAlias = Union[Literal["invite", "reset"], str]

JobEnd: TypeAlias = Union[Literal["succeeded", "failed", "cancelled", "timed_out"], str]

KernelStage: TypeAlias = Union[Literal["queued", "sandbox", "environment", "kernel", "session"], str]

KernelState: TypeAlias = Union[Literal["starting", "ready", "restarting", "stopped"], str]

KernelStopReason: TypeAlias = Union[Literal["idle", "lifetime"], str]

KernelStopped: TypeAlias = Union[Literal["user", "idle", "lifetime", "admin", "crash"], str]

Kind: TypeAlias = Union[Literal["value", "none", "other", "idle", "not_attributed"], str]

LineKind: TypeAlias = Union[Literal["same", "added", "removed"], str]

ListedKind: TypeAlias = Union[Literal["table", "partitioned", "view", "materialized_view", "foreign"], str]

LoadEncoding: TypeAlias = Literal["utf8", "latin1", "utf16"]

LoadFormat: TypeAlias = Union["LoadFormatCsv", "LoadFormatJson", "LoadFormatParquet"]

LoadMisfit: TypeAlias = Literal["fail", "empty"]

LoadMode: TypeAlias = Literal["preview", "create", "append"]

MaintenanceSource: TypeAlias = Union[Literal["default", "workspace", "table"], str]

McpClientId: TypeAlias = str

McpDataTools: TypeAlias = Union[Literal["on", "metadata_only", "off"], str]

NetworkAllowlistMode: TypeAlias = Union[Literal["off", "allowlist", "private_link_only"], str]

NewCatalogKind: TypeAlias = Literal["managed", "foreign"]

NoForecast: TypeAlias = Union[Literal["no_rate", "month_too_young", "too_little_history"], str]

NoticeId: TypeAlias = str

ObjectPrivilege: TypeAlias = Union[Literal["READ", "WRITE", "MANAGE"], str]

OidcProviderId: TypeAlias = str

OnExceeded: TypeAlias = Union[Literal["alert", "cancel_queries"], str]

OnNoData: TypeAlias = Literal["no_data", "ok", "triggered"]

OnboardingSampleState: TypeAlias = Union[Literal["absent", "installing", "installed", "failed"], str]

OnboardingStepName: TypeAlias = Union[Literal["installed", "organization", "mcp_connected", "data_connected", "first_query"], str]

OperationId: TypeAlias = str

OperationState: TypeAlias = Union[Literal["pending", "running", "succeeded", "failed", "cancelled"], str]

Operator: TypeAlias = Literal["gt", "gte", "lt", "lte", "eq", "ne"]

OrgId: TypeAlias = str

OutputState: TypeAlias = Union[Literal["captured", "not_requested", "unavailable"], str]

PageToken: TypeAlias = str

PanelSource: TypeAlias = Union["PanelSourceSavedQuery", "PanelSourceSql", "PanelSourceNone"]

ParameterType: TypeAlias = Literal["string", "long", "double", "boolean", "date", "timestamp"]

PartReason: TypeAlias = Union[Literal["timeout", "error", "diagnosis_behind", "failures", "compute_failed", "pool_full", "slow", "migrations_behind", "binary_too_old", "not_configured", "not_writable", "not_a_folder", "replaced", "full", "not_installed", "renewal_due", "expired", "not_running", "low", "very_low", "overdue", "kit_outdated"], str]

PersonId: TypeAlias = str

PersonState: TypeAlias = Union[Literal["pending", "active", "deactivated"], str]

PinnedField: TypeAlias = Union[Literal["idle_timeout", "concurrency"], str]

PipelineTrigger: TypeAlias = dict[str, Any]

PrincipalKind: TypeAlias = Union[Literal["person", "team", "service_principal", "agent"], str]

Privilege: TypeAlias = Union[Literal["USE", "RUN", "MANAGE"], str]

ProposalId: TypeAlias = str

ProposalKind: TypeAlias = Union[Literal["api", "diff"], str]

ProposalPayload: TypeAlias = dict[str, Any]

ProposalState: TypeAlias = Union[Literal["open", "approved", "applying", "applied", "failed", "rejected", "withdrawn", "expired"], str]

PublicationOwner: TypeAlias = Literal["provided", "managed"]

QueryPhase: TypeAlias = Union[Literal["live", "history"], str]

RecentKind: TypeAlias = Union[Literal["query", "notebook", "run"], str]

Reduce: TypeAlias = Literal["first", "min", "max", "sum", "avg"]

Refresh: TypeAlias = Literal["off", "one_minute", "five_minutes", "fifteen_minutes", "one_hour"]

RepairVersion: TypeAlias = Literal["current", "original"]

ResultShareState: TypeAlias = Union[Literal["copying", "ready", "failed", "ended"], str]

Role: TypeAlias = Union[Literal["viewer", "operator", "admin", "org_admin"], str]

ScopeState: TypeAlias = Union[Literal["active", "deleted", "not_declared"], str]

SecondStepKind: TypeAlias = Union[Literal["totp", "passkey"], str]

Secret: TypeAlias = str

SecretKind: TypeAlias = Union[Literal["generic", "git_credential"], str]

SecurableKind: TypeAlias = Union[Literal["catalog", "schema", "table", "view", "metric_view", "materialized_view", "streaming_table", "function", "volume", "registered_model", "index", "model", "mcp_service", "space", "secret"], str]

ServicePrincipalId: TypeAlias = str

SessionId: TypeAlias = str

SetupLinkKind: TypeAlias = Union[Literal["setup", "recover"], str]

SignInState: TypeAlias = Union[Literal["signed_in", "second_step", "enrol"], str]

SizeDirection: TypeAlias = Union[Literal["larger", "smaller"], str]

SizeReason: TypeAlias = Union[Literal["out_of_memory", "spill", "low_use"], str]

SourceService: TypeAlias = Literal["self_managed", "amazon_rds", "other"]

Standing: TypeAlias = Union[Literal["owner", "org_admin"], str]

StatementTokenRequest: TypeAlias = dict[str, Any]

StatementsUnavailable: TypeAlias = Union[Literal["no_member", "engine_has_no_statements", "engine_lacks_compute_audience", "job_compute", "registered"], str]

StorageCredentialId: TypeAlias = str

SupportId: TypeAlias = str

TableId: TypeAlias = str

TablesUpdated: TypeAlias = Union[Literal["any_of", "all_of"], str]

TagAssignmentId: TypeAlias = str

TagPolicyId: TypeAlias = str

TagPolicyKind: TypeAlias = Union[Literal["mask", "row_filter"], str]

TeamId: TypeAlias = str

Theme: TypeAlias = Union[Literal["system", "light", "dark"], str]

TicketRight: TypeAlias = Union[Literal["read", "edit", "run"], str]

TlsRoot: TypeAlias = Union[Literal["public", "platform", "admin"], str]

TokenId: TypeAlias = str

TokenKind: TypeAlias = Union[Literal["personal", "service", "cli", "exchange"], str]

TokenScope: TypeAlias = Union[Literal["read", "run", "write"], str]

TrustProvider: TypeAlias = Union[Literal["github", "gitlab", "kubernetes"], str]

TrustRuleId: TypeAlias = str

UsageBasis: TypeAlias = Union[Literal["queries", "hours"], str]

UsageScope: TypeAlias = Union[Literal["workspace", "own"], str]

VariableKind: TypeAlias = Union["VariableKindText", "VariableKindList", "VariableKindQuery"]

VersionKind: TypeAlias = Union[Literal["save", "outside"], str]

Viz: TypeAlias = Union["VizNumber", "VizLine", "VizBar", "VizTable", "VizText"]

WireState: TypeAlias = Union[Literal["pending", "running", "succeeded", "failed", "cancelled"], str]

WorkspaceId: TypeAlias = str

WorkspaceState: TypeAlias = Union[Literal["creating", "active", "deleted"], str]


__all__ = [
    "OPERATIONS",
    "AcceptInvitation",
    "Accepted",
    "AccessRequest",
    "AccessRequestApprove",
    "AccessRequestCreate",
    "AccessRequestPage",
    "AccessRequestState",
    "AddedPerson",
    "AdmitAgent",
    "Agent",
    "AgentCredential",
    "AgentCredentialId",
    "AgentLimits",
    "AgentLimitsAnswer",
    "AgentOwner",
    "AgentOwnerKind",
    "AgentSettings",
    "AgentSettingsAnswer",
    "AgentState",
    "Alert",
    "AlertEvaluation",
    "AlertEventItem",
    "AlertKind",
    "AlertObject",
    "AlertRule",
    "AlertRuleChange",
    "Attempt",
    "Attention",
    "AttentionKind",
    "AuditActionInfo",
    "AuditActions",
    "AuditChange",
    "AuditDigest",
    "AuditDigestDay",
    "AuditEntry",
    "AuditFieldInfo",
    "AuditObject",
    "AuditParty",
    "AutoBounds",
    "AutoDecision",
    "AutoDecisionList",
    "Backfill",
    "BackfillEstimate",
    "BackfillPlan",
    "BackfillRuns",
    "Backup",
    "BackupId",
    "BackupReason",
    "BackupSchedule",
    "BackupScheduleUpdate",
    "BackupState",
    "BackupTarget",
    "BackupTrigger",
    "BeaconBatch",
    "BeaconEvent",
    "BranchCreate",
    "BranchItem",
    "BranchScopeWord",
    "BranchStateWord",
    "BudgetAlert",
    "BudgetBody",
    "BudgetCreate",
    "BudgetList",
    "BudgetPatch",
    "BudgetPeriod",
    "BudgetScope",
    "BudgetScopeCreate",
    "BudgetScopeKind",
    "BudgetState",
    "BudgetStatus",
    "BudgetUnit",
    "CancelBackfill",
    "CapabilityReport",
    "CapturedColumn",
    "CatalogColumn",
    "CatalogCreate",
    "CatalogItem",
    "CatalogPatch",
    "CatalogRefresh",
    "CauseCount",
    "CdcScript",
    "CdcScriptRequest",
    "CdcSlot",
    "CdcTable",
    "Certification",
    "CertificationBody",
    "CertificationPage",
    "CertificationStatus",
    "ChainLink",
    "Change",
    "ChangeAgent",
    "ChangeKind",
    "ChangeResultShare",
    "ChangedDataset",
    "CheckDefinition",
    "CheckoutGitBranch",
    "ClientConsent",
    "ClientDecided",
    "ClientDecision",
    "ClientRegistration",
    "ClientRequest",
    "ClosedPage",
    "ClosedReason",
    "ColumnsOf",
    "CommitGitCopy",
    "CommitItem",
    "CompleteRequest",
    "CompletedPart",
    "Compute",
    "ComputeCapabilities",
    "ComputeComplianceList",
    "ComputeCreate",
    "ComputeEvent",
    "ComputeEventList",
    "ComputeId",
    "ComputeLimits",
    "ComputeList",
    "ComputeMode",
    "ComputeNonCompliance",
    "ComputePatch",
    "ComputePolicy",
    "ComputePolicyCreate",
    "ComputePolicyList",
    "ComputePolicyPatch",
    "ComputePrincipal",
    "ComputeQuery",
    "ComputeQueryList",
    "ComputeResize",
    "ComputeSession",
    "ComputeSessionList",
    "ComputeSize",
    "ComputeSizeAdvice",
    "ComputeSizeList",
    "ComputeToken",
    "ComputeView",
    "Condition",
    "ConditionAnyRows",
    "ConditionThreshold",
    "Connection",
    "ConnectionId",
    "ConnectionOptions",
    "ConnectionSession",
    "Connector",
    "ConnectorField",
    "ConnectorFieldType",
    "ConnectorManifest",
    "ConnectorSecret",
    "ContextDocument",
    "ContextItem",
    "ContextItemId",
    "CostTagKey",
    "CostTagKeys",
    "CostTags",
    "CoverageWeek",
    "CreateAgent",
    "CreateAlert",
    "CreateConnection",
    "CreateCredential",
    "CreateDashboard",
    "CreateExternalLocation",
    "CreateGitCopy",
    "CreateJob",
    "CreateNotebookSession",
    "CreatePipeline",
    "CreateReportToken",
    "CreateResultShare",
    "CreateSavedQuery",
    "CreateStorageCredential",
    "CreatedReportToken",
    "CreatedToken",
    "CreatedTrustRule",
    "CreatedWebhook",
    "Credential",
    "CredentialId",
    "CredentialKind",
    "CredentialRename",
    "Credentials",
    "CredentialsAnswer",
    "CredentialsMode",
    "CredentialsRequest",
    "CurrentPipelineTrigger",
    "Dashboard",
    "DashboardObject",
    "DashboardRun",
    "DashboardVersion",
    "DatasetClass",
    "DatasetKind",
    "DatasetPipeline",
    "DatasetRefresh",
    "DatasetRefreshEntry",
    "DatasetState",
    "DatasetUsage",
    "DatasetUsageDay",
    "Deactivate",
    "Decision",
    "DefinitionProblems",
    "DeleteAnswer",
    "DeletedFile",
    "DeployPipeline",
    "DeployRequest",
    "Deprecated",
    "DeviceCode",
    "DeviceRequest",
    "DeviceStart",
    "DiffLine",
    "DiscardGitChanges",
    "DropAnswer",
    "DroppedList",
    "DroppedObject",
    "Edition",
    "Effective",
    "EmailOutcome",
    "EmailReason",
    "EmailResult",
    "Encryption",
    "Endpoints",
    "EndpointsNote",
    "Enforcement",
    "Enrolled",
    "ErrorBody",
    "ErrorCode",
    "ErrorDetails",
    "ErrorEnvelope",
    "ExplainRequest",
    "Explanation",
    "ExternalLocation",
    "ExternalLocationId",
    "FailureCount",
    "FieldProblem",
    "Figures",
    "FileEntry",
    "FileId",
    "FileList",
    "FileRead",
    "FileVersionEntry",
    "FileVersionList",
    "FileWriteHandleId",
    "FireTime",
    "FiresPage",
    "FiresPreview",
    "FirstStep",
    "FirstSteps",
    "FlagList",
    "FlagRule",
    "FlagUpdate",
    "FlagValue",
    "FlagView",
    "FloorReplace",
    "ForeignColumn",
    "ForeignOptions",
    "ForeignPatch",
    "ForeignTable",
    "ForeignTableDetail",
    "ForeignTableList",
    "GitChange",
    "GitConflict",
    "GitCopy",
    "GitCopyList",
    "GitOperation",
    "GitOperationError",
    "GitSecret",
    "GitSide",
    "GitTake",
    "Grant",
    "GrantChange",
    "GrantId",
    "GrantSource",
    "GrantType",
    "GrantWarning",
    "GrantWarningCode",
    "GraphDataset",
    "GraphRead",
    "GridPos",
    "Group",
    "HandleRequest",
    "HandoverState",
    "HealthBody",
    "HealthCheck",
    "HealthCheckKind",
    "HealthGrade",
    "HealthLevel",
    "HealthState",
    "HealthUnknown",
    "HomeBody",
    "HomeCompute",
    "IdleBasis",
    "Invitation",
    "InvitationPurpose",
    "InvitedWorkspace",
    "IssuedToken",
    "Job",
    "JobAttribution",
    "JobEnd",
    "JobFire",
    "JobPrincipal",
    "JobTeam",
    "JobVersion",
    "Kernel",
    "KernelList",
    "KernelStage",
    "KernelState",
    "KernelStopReason",
    "KernelStopped",
    "KeySet",
    "Kind",
    "LastFailure",
    "LimitEnforcement",
    "Limits",
    "LimitsBody",
    "LineKind",
    "LineageCoveredSource",
    "LineageGraphAnswer",
    "LineageGraphEdge",
    "LineageGraphNode",
    "LineageImpactAnswer",
    "LineageImpactGroup",
    "LineageIncompleteDefinition",
    "LineageUse",
    "LineageUsedByAnswer",
    "LineageUsedByCoverage",
    "ListedKernel",
    "ListedKind",
    "LoadColumn",
    "LoadEncoding",
    "LoadFormat",
    "LoadFormatCsv",
    "LoadFormatJson",
    "LoadFormatParquet",
    "LoadMisfit",
    "LoadMode",
    "LoadSourceFile",
    "LoadTarget",
    "LogLine",
    "LogPage",
    "LookupAnswer",
    "LookupItem",
    "MailServer",
    "Maintenance",
    "MaintenanceExpiry",
    "MaintenanceExpiryUpdate",
    "MaintenanceFlag",
    "MaintenanceNumber",
    "MaintenanceOrphans",
    "MaintenanceOrphansUpdate",
    "MaintenanceSource",
    "MaintenanceUpdate",
    "McpClientId",
    "McpDataTools",
    "McpToken",
    "McpTokenError",
    "McpTokenRequest",
    "Me",
    "MePatch",
    "Member",
    "MoveAnswer",
    "MoveRequest",
    "MuteAnswer",
    "Named",
    "NetworkAllowlist",
    "NetworkAllowlistEntry",
    "NetworkAllowlistMode",
    "NetworkAllowlistPut",
    "NetworkAllowlistTest",
    "NetworkAllowlistTested",
    "NewAlertRule",
    "NewCatalogKind",
    "NewCredential",
    "NewFlagRule",
    "NewMailServer",
    "NewMember",
    "NewOidcProvider",
    "NewPasskey",
    "NewPerson",
    "NewTag",
    "NewTagPolicy",
    "NewToken",
    "NewTrustRule",
    "NewWebhook",
    "NoForecast",
    "NotMetered",
    "NotebookHandover",
    "NotebookPerson",
    "NotebookPresence",
    "NotebookSession",
    "NotebookTicket",
    "NotebookTicketRequest",
    "Notice",
    "NoticeId",
    "ObjectAuthor",
    "ObjectDiff",
    "ObjectExport",
    "ObjectGrants",
    "ObjectItem",
    "ObjectPatch",
    "ObjectPrivilege",
    "ObjectSummary",
    "ObjectVersion",
    "OidcBegin",
    "OidcChoice",
    "OidcProvider",
    "OidcProviderId",
    "OidcProviderPatch",
    "OnExceeded",
    "OnNoData",
    "Onboarding",
    "OnboardingSample",
    "OnboardingSampleState",
    "OnboardingStep",
    "OnboardingStepName",
    "OneTimeCode",
    "OneUseCode",
    "Operation",
    "OperationId",
    "OperationState",
    "Operator",
    "OrgGrantChange",
    "OrgId",
    "OrgNamed",
    "OrgQuotaValues",
    "OrgQuotas",
    "Organization",
    "OutputState",
    "Overview",
    "OverviewAdministrators",
    "OverviewOrganization",
    "OverviewPeople",
    "OverviewProvider",
    "OverviewSignIn",
    "OverviewSystem",
    "OverviewWorkspace",
    "OverviewWorkspaces",
    "OwnedObject",
    "PageToken",
    "Panel",
    "PanelRef",
    "PanelRun",
    "PanelSource",
    "PanelSourceNone",
    "PanelSourceSavedQuery",
    "PanelSourceSql",
    "Parameter",
    "ParameterType",
    "PartReason",
    "PartReport",
    "PasskeyChallenge",
    "PasskeyResponse",
    "PasswordChange",
    "PasswordSignIn",
    "PatchJob",
    "PatchPipeline",
    "Person",
    "PersonId",
    "PersonPatch",
    "PersonState",
    "PinnedField",
    "Pipeline",
    "PipelineChanges",
    "PipelineCheck",
    "PipelineEvent",
    "PipelineFile",
    "PipelineGraph",
    "PipelinePlan",
    "PipelinePrincipal",
    "PipelineRun",
    "PipelineTrigger",
    "PipelineTriggerState",
    "PipelineTriggers",
    "PipelineVersion",
    "PlanChange",
    "PlanDrift",
    "PlanIdentity",
    "PlanRequest",
    "PlannedDataset",
    "PointsBody",
    "PrincipalChoice",
    "PrincipalChoices",
    "PrincipalKind",
    "PrincipalRef",
    "Privilege",
    "ProjectDeployment",
    "ProjectDeploymentDetail",
    "ProjectDeploymentResource",
    "ProjectDrift",
    "ProjectDriftField",
    "ProjectDriftItem",
    "ProjectPlan",
    "ProjectPrincipal",
    "ProjectTarget",
    "ProjectTargetItem",
    "ProjectTargetPerson",
    "Proposal",
    "ProposalDetail",
    "ProposalId",
    "ProposalKind",
    "ProposalPayload",
    "ProposalState",
    "ProviderCheck",
    "ProviderTest",
    "PublicationOwner",
    "PurgeAnswer",
    "QueryPhase",
    "QueryRecord",
    "RecentItem",
    "RecentKind",
    "RecoveredGitFile",
    "RecoveryCodes",
    "Redirect",
    "Reduce",
    "Refresh",
    "RegisteredClient",
    "RenameRequest",
    "RepairRun",
    "RepairVersion",
    "ReportToken",
    "ReportTokens",
    "ReportedByCompute",
    "ReportsSeen",
    "ResetSignIn",
    "ResolveGitConflict",
    "ResourceBody",
    "ResourceGroup",
    "ResourceGroupList",
    "ResourceRef",
    "RestoreRequest",
    "RestoreVersion",
    "ResultColumn",
    "ResultLimits",
    "ResultPage",
    "ResultShare",
    "ResultSharePage",
    "ResultShareState",
    "Role",
    "RoleBinding",
    "Roles",
    "RotateConnection",
    "RotationStarted",
    "RuleCoverage",
    "Run",
    "RunBrief",
    "RunDashboard",
    "RunEvent",
    "RunJob",
    "RunPipeline",
    "RunRequest",
    "Sandbox",
    "SandboxEnd",
    "SandboxFor",
    "SandboxList",
    "SandboxPrincipal",
    "SandboxTrouble",
    "SavedQuery",
    "SavedQueryObject",
    "SavedQueryVersion",
    "SchemaCreate",
    "SchemaItem",
    "ScopeState",
    "SearchAnswer",
    "SecondStepKind",
    "Secret",
    "SecretCreate",
    "SecretItem",
    "SecretKind",
    "SecretPatch",
    "SecretRotate",
    "SecurableKind",
    "ServicePrincipal",
    "ServicePrincipalId",
    "Session",
    "SessionId",
    "SessionPrincipal",
    "SetPipelineTriggers",
    "Setting",
    "SettingValue",
    "Setup",
    "SetupLink",
    "SetupLinkKind",
    "Shared",
    "SharedPage",
    "SignIn",
    "SignInMethods",
    "SignInState",
    "SizeAdvice",
    "SizeDirection",
    "SizeFigures",
    "SizeReason",
    "SourceService",
    "Standing",
    "StartBackfill",
    "StartWaiting",
    "StartedGitCopy",
    "StatementBody",
    "StatementFailure",
    "StatementPosition",
    "StatementToken",
    "StatementTokenRequest",
    "StatementsCapability",
    "StatementsUnavailable",
    "StatsItem",
    "StoppedByBudget",
    "StoppedRuns",
    "StorageCredential",
    "StorageCredentialId",
    "StorageIdentity",
    "SuffixBody",
    "SupportId",
    "SuspendAgent",
    "SwitchNotebookCompute",
    "SystemHealthBody",
    "TableHealth",
    "TableId",
    "TableLoadRequest",
    "TableStats",
    "TablesUpdated",
    "Tag",
    "TagAssignment",
    "TagAssignmentBody",
    "TagAssignmentId",
    "TagAssignmentPage",
    "TagPatch",
    "TagPolicy",
    "TagPolicyId",
    "TagPolicyKind",
    "TaskOutput",
    "TasksOfRun",
    "TasksOfRuns",
    "Team",
    "TeamId",
    "TeamRef",
    "TestConnection",
    "Theme",
    "TicketRight",
    "TlsRoot",
    "Token",
    "TokenId",
    "TokenKind",
    "TokenRequest",
    "TokenScope",
    "TotpConfirm",
    "TotpEnrolment",
    "TransferAgent",
    "TransferPipeline",
    "TriggerRef",
    "TrustProvider",
    "TrustRule",
    "TrustRuleId",
    "UndropAnswer",
    "UndropRequest",
    "UpdateAlert",
    "UpdateConnection",
    "UpdateDashboard",
    "UpdateExternalLocation",
    "UpdateSavedQuery",
    "UpdateStorageCredential",
    "UploadAnswer",
    "UploadPart",
    "UploadPartUrl",
    "UploadRequest",
    "UploadState",
    "UsageBasis",
    "UsageBody",
    "UsageForecast",
    "UsageScope",
    "Variable",
    "VariableKind",
    "VariableKindList",
    "VariableKindQuery",
    "VariableKindText",
    "VersionFacts",
    "VersionInfo",
    "VersionKind",
    "Viz",
    "VizBar",
    "VizLine",
    "VizNumber",
    "VizTable",
    "VizText",
    "VolumeCreate",
    "WatchCdcSlot",
    "Webhook",
    "WebhookChange",
    "WebhookDelivery",
    "WireState",
    "Workspace",
    "WorkspaceAuditDigest",
    "WorkspaceFlags",
    "WorkspaceId",
    "WorkspaceNamed",
    "WorkspaceQuota",
    "WorkspaceQuotaValue",
    "WorkspaceQuotas",
    "WorkspaceRole",
    "WorkspaceState",
    "WriteContextItem",
]


OPERATIONS: dict[str, tuple[str, str]] = {
    "abort_file_upload": ("POST", "/api/v1/w/{ws}/volumes/{vol}/files:abort"),
    "abort_git_merge": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:abort-merge"),
    "accept_invitation": ("POST", "/api/v1/auth/invitations/{code}:accept"),
    "accept_proposal": ("POST", "/api/v1/w/{ws}/proposals/{proposal}:accept"),
    "add_grants": ("POST", "/api/v1/w/{ws}/grants"),
    "add_member": ("POST", "/api/v1/w/{ws}/members"),
    "add_org_grants": ("POST", "/api/v1/org/grants"),
    "add_passkey_begin": ("POST", "/api/v1/me/credentials/passkey:begin"),
    "add_passkey_finish": ("POST", "/api/v1/me/credentials/passkey:finish"),
    "add_person": ("POST", "/api/v1/org/people"),
    "add_team_member": ("POST", "/api/v1/org/teams/{team}/members"),
    "add_totp_begin": ("POST", "/api/v1/me/credentials/totp:begin"),
    "add_totp_finish": ("POST", "/api/v1/me/credentials/totp:finish"),
    "admit_agent": ("POST", "/api/v1/w/{ws}/agents"),
    "approve_access_request": ("POST", "/api/v1/w/{ws}/access-requests/{request}:approve"),
    "approve_device_request": ("POST", "/api/v1/me/device-requests/{user_code}:approve"),
    "assign_tag": ("PUT", "/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}"),
    "authorize_mcp_client": ("GET", "/api/v1/auth/authorize"),
    "backfill_job": ("POST", "/api/v1/w/{ws}/jobs/{job}:backfill"),
    "cancel_backfill": ("POST", "/api/v1/w/{ws}/backfills/{backfill}:cancel"),
    "cancel_compute_query": ("POST", "/api/v1/w/{ws}/computes/{compute}/sessions/{session}/queries/{query}:cancel"),
    "cancel_operation": ("POST", "/api/v1/w/{ws}/operations/{op}:cancel"),
    "cancel_org_operation": ("POST", "/api/v1/org/operations/{op}:cancel"),
    "cancel_project_deployment": ("POST", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}:cancel"),
    "cancel_run": ("POST", "/api/v1/w/{ws}/runs/{run}:cancel"),
    "cancel_statement": ("POST", "/api/v1/w/{ws}/statements/{statement}:cancel"),
    "cdc_setup_script": ("POST", "/api/v1/w/{ws}/connections/{con}:cdc-script"),
    "change_my_password": ("POST", "/api/v1/me/credentials/password:change"),
    "change_result_share": ("PATCH", "/api/v1/w/{ws}/result-shares/{share}"),
    "check_job_definition": ("POST", "/api/v1/w/{ws}/job-definitions/check"),
    "checkout_git_branch": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:checkout"),
    "close_compute_session": ("POST", "/api/v1/w/{ws}/computes/{compute}/sessions/{session}:close"),
    "commit_git_copy": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:commit"),
    "complete_file_upload": ("POST", "/api/v1/w/{ws}/volumes/{vol}/files:complete"),
    "create_access_request": ("POST", "/api/v1/w/{ws}/access-requests"),
    "create_agent": ("POST", "/api/v1/org/agents"),
    "create_agent_credential": ("POST", "/api/v1/org/agents/{agent}/credentials"),
    "create_alert": ("POST", "/api/v1/w/{ws}/alerts"),
    "create_alert_rule": ("POST", "/api/v1/w/{ws}/alert-rules"),
    "create_backup": ("POST", "/api/v1/org/system/backups"),
    "create_branch": ("POST", "/api/v1/w/{ws}/branches"),
    "create_budget": ("POST", "/api/v1/w/{ws}/budgets"),
    "create_catalog": ("POST", "/api/v1/w/{ws}/catalogs"),
    "create_compute": ("POST", "/api/v1/w/{ws}/computes"),
    "create_compute_policy": ("POST", "/api/v1/w/{ws}/compute-policies"),
    "create_compute_report_token": ("POST", "/api/v1/w/{ws}/computes/{compute}/report-tokens"),
    "create_compute_token": ("POST", "/api/v1/w/{ws}/computes/{compute}/tokens"),
    "create_connection": ("POST", "/api/v1/w/{ws}/connections"),
    "create_context_item": ("POST", "/api/v1/w/{ws}/context"),
    "create_dashboard": ("POST", "/api/v1/w/{ws}/dashboards"),
    "create_external_location": ("POST", "/api/v1/w/{ws}/external-locations"),
    "create_git_copy": ("POST", "/api/v1/w/{ws}/git-copies"),
    "create_job": ("POST", "/api/v1/w/{ws}/jobs"),
    "create_my_token": ("POST", "/api/v1/me/tokens"),
    "create_notebook_session": ("POST", "/api/v1/w/{ws}/notebook-sessions"),
    "create_notebook_ticket": ("POST", "/api/v1/w/{ws}/notebook-tickets"),
    "create_oidc_provider": ("POST", "/api/v1/org/oidc-providers"),
    "create_pipeline": ("POST", "/api/v1/w/{ws}/pipelines"),
    "create_project_deployment": ("POST", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments"),
    "create_result_share": ("POST", "/api/v1/w/{ws}/result-shares"),
    "create_saved_query": ("POST", "/api/v1/w/{ws}/saved-queries"),
    "create_schema": ("POST", "/api/v1/w/{ws}/catalogs/{cat}/schemas"),
    "create_secret": ("POST", "/api/v1/w/{ws}/secrets"),
    "create_service_principal": ("POST", "/api/v1/org/service-principals"),
    "create_service_token": ("POST", "/api/v1/org/service-principals/{service_principal}/tokens"),
    "create_statement_token": ("POST", "/api/v1/w/{ws}/computes/{compute}/statement-tokens"),
    "create_storage_credential": ("POST", "/api/v1/w/{ws}/storage-credentials"),
    "create_tag": ("POST", "/api/v1/w/{ws}/tags"),
    "create_tag_policy": ("POST", "/api/v1/w/{ws}/tags/{tag}/policies"),
    "create_team": ("POST", "/api/v1/org/teams"),
    "create_trust_rule": ("POST", "/api/v1/org/service-principals/{service_principal}/trust-rules"),
    "create_volume": ("POST", "/api/v1/w/{ws}/schemas/{sch}/volumes"),
    "create_webhook": ("POST", "/api/v1/w/{ws}/webhooks"),
    "create_workspace": ("POST", "/api/v1/org/workspaces"),
    "deactivate_person": ("POST", "/api/v1/org/people/{person}:deactivate"),
    "deactivate_service_principal": ("POST", "/api/v1/org/service-principals/{service_principal}:deactivate"),
    "decide_client_consent": ("POST", "/api/v1/me/client-consent"),
    "declare_cost_tags": ("PUT", "/api/v1/org/cost-tags"),
    "decline_access_request": ("POST", "/api/v1/w/{ws}/access-requests/{request}:decline"),
    "delete_agent": ("DELETE", "/api/v1/org/agents/{agent}"),
    "delete_agent_credential": ("DELETE", "/api/v1/org/agents/{agent}/credentials/{credential}"),
    "delete_alert": ("DELETE", "/api/v1/w/{ws}/alerts/{alert}"),
    "delete_alert_rule": ("DELETE", "/api/v1/w/{ws}/alert-rules/{rule}"),
    "delete_budget": ("DELETE", "/api/v1/w/{ws}/budgets/{budget}"),
    "delete_compute": ("DELETE", "/api/v1/w/{ws}/computes/{compute}"),
    "delete_compute_policy": ("DELETE", "/api/v1/w/{ws}/compute-policies/{policy}"),
    "delete_connection": ("DELETE", "/api/v1/w/{ws}/connections/{con}"),
    "delete_context_item": ("DELETE", "/api/v1/w/{ws}/context/{item}"),
    "delete_dashboard": ("DELETE", "/api/v1/w/{ws}/dashboards/{dashboard}"),
    "delete_external_location": ("DELETE", "/api/v1/w/{ws}/external-locations/{xlc}"),
    "delete_file": ("DELETE", "/api/v1/w/{ws}/volumes/{vol}/files/{path}"),
    "delete_flag": ("DELETE", "/api/v1/org/flags/{flag}"),
    "delete_flag_rule": ("DELETE", "/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}"),
    "delete_git_copy": ("DELETE", "/api/v1/w/{ws}/git-copies/{copy}"),
    "delete_job": ("DELETE", "/api/v1/w/{ws}/jobs/{job}"),
    "delete_my_credential": ("DELETE", "/api/v1/me/credentials/{credential}"),
    "delete_my_current_token": ("DELETE", "/api/v1/me/tokens/current"),
    "delete_my_session": ("DELETE", "/api/v1/me/sessions/{session}"),
    "delete_my_token": ("DELETE", "/api/v1/me/tokens/{token}"),
    "delete_notebook_session": ("DELETE", "/api/v1/w/{ws}/notebook-sessions/{session}"),
    "delete_oidc_provider": ("DELETE", "/api/v1/org/oidc-providers/{provider}"),
    "delete_org_mail": ("DELETE", "/api/v1/org/mail"),
    "delete_pipeline": ("DELETE", "/api/v1/w/{ws}/pipelines/{pipeline}"),
    "delete_saved_query": ("DELETE", "/api/v1/w/{ws}/saved-queries/{saved_query}"),
    "delete_service_principal": ("DELETE", "/api/v1/org/service-principals/{service_principal}"),
    "delete_service_token": ("DELETE", "/api/v1/org/service-principals/{service_principal}/tokens/{token}"),
    "delete_storage_credential": ("DELETE", "/api/v1/w/{ws}/storage-credentials/{scr}"),
    "delete_tag": ("DELETE", "/api/v1/w/{ws}/tags/{tag}"),
    "delete_tag_policy": ("DELETE", "/api/v1/w/{ws}/tags/{tag}/policies/{id}"),
    "delete_team": ("DELETE", "/api/v1/org/teams/{team}"),
    "delete_trust_rule": ("DELETE", "/api/v1/org/service-principals/{service_principal}/trust-rules/{rule}"),
    "delete_webhook": ("DELETE", "/api/v1/w/{ws}/webhooks/{webhook}"),
    "delete_workspace": ("DELETE", "/api/v1/org/workspaces/{ws}"),
    "deny_device_request": ("POST", "/api/v1/me/device-requests/{user_code}:deny"),
    "deploy_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:deploy"),
    "diff_dashboard_versions": ("GET", "/api/v1/w/{ws}/dashboards/{dashboard}/diff"),
    "diff_saved_query_versions": ("GET", "/api/v1/w/{ws}/saved-queries/{saved_query}/diff"),
    "discard_branch": ("DELETE", "/api/v1/w/{ws}/branches/{branch}"),
    "discard_git_changes": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:discard"),
    "dismiss_my_notice": ("POST", "/api/v1/me/notices/{notice}:dismiss"),
    "dismiss_onboarding": ("POST", "/api/v1/w/{ws}/onboarding:dismiss"),
    "drop_catalog": ("DELETE", "/api/v1/w/{ws}/catalogs/{cat}"),
    "drop_object": ("DELETE", "/api/v1/w/{ws}/objects/{id}"),
    "drop_schema": ("DELETE", "/api/v1/w/{ws}/schemas/{sch}"),
    "end_result_share": ("DELETE", "/api/v1/w/{ws}/result-shares/{share}"),
    "evaluate_alert": ("POST", "/api/v1/w/{ws}/alerts/{alert}:evaluate"),
    "explain_access": ("POST", "/api/v1/w/{ws}/access:explain"),
    "export_alert": ("GET", "/api/v1/w/{ws}/alerts/{alert}/export"),
    "export_dashboard": ("GET", "/api/v1/w/{ws}/dashboards/{dashboard}/export"),
    "export_saved_query": ("GET", "/api/v1/w/{ws}/saved-queries/{saved_query}/export"),
    "find_principals": ("GET", "/api/v1/w/{ws}/principals"),
    "get_agent": ("GET", "/api/v1/org/agents/{agent}"),
    "get_agent_limits": ("GET", "/api/v1/w/{ws}/agents/{agent}/limits"),
    "get_agent_settings": ("GET", "/api/v1/w/{ws}/settings/agents"),
    "get_alert": ("GET", "/api/v1/w/{ws}/alerts/{alert}"),
    "get_alert_rule": ("GET", "/api/v1/w/{ws}/alert-rules/{rule}"),
    "get_audit_record": ("GET", "/api/v1/w/{ws}/audit/{record}"),
    "get_backfill": ("GET", "/api/v1/w/{ws}/backfills/{backfill}"),
    "get_backup_schedule": ("GET", "/api/v1/org/system/backup-schedule"),
    "get_branch": ("GET", "/api/v1/w/{ws}/branches/{branch}"),
    "get_budget": ("GET", "/api/v1/w/{ws}/budgets/{budget}"),
    "get_budget_status": ("GET", "/api/v1/w/{ws}/budgets/{budget}/status"),
    "get_catalog": ("GET", "/api/v1/w/{ws}/catalogs/{cat}"),
    "get_client_consent": ("GET", "/api/v1/me/client-consent"),
    "get_compute": ("GET", "/api/v1/w/{ws}/computes/{compute}"),
    "get_compute_capabilities": ("GET", "/api/v1/w/{ws}/computes/{compute}/capabilities"),
    "get_compute_policy": ("GET", "/api/v1/w/{ws}/compute-policies/{policy}"),
    "get_compute_workload": ("GET", "/api/v1/w/{ws}/computes/{compute}/workload"),
    "get_connection": ("GET", "/api/v1/w/{ws}/connections/{con}"),
    "get_connector_manifest": ("GET", "/api/v1/w/{ws}/connectors/{kind}/manifest"),
    "get_cost_tags": ("GET", "/api/v1/org/cost-tags"),
    "get_dashboard": ("GET", "/api/v1/w/{ws}/dashboards/{dashboard}"),
    "get_dashboard_version": ("GET", "/api/v1/w/{ws}/dashboards/{dashboard}/versions/{number}"),
    "get_dataset_refresh": ("GET", "/api/v1/w/{ws}/datasets/{full_name}/refreshes/{refresh}"),
    "get_dataset_state": ("GET", "/api/v1/w/{ws}/datasets/{full_name}/state"),
    "get_dataset_usage": ("GET", "/api/v1/w/{ws}/datasets/{full_name}/usage"),
    "get_device_request": ("GET", "/api/v1/me/device-requests/{user_code}"),
    "get_external_location": ("GET", "/api/v1/w/{ws}/external-locations/{xlc}"),
    "get_failure_causes": ("GET", "/api/v1/w/{ws}/failure-causes"),
    "get_file_upload": ("GET", "/api/v1/w/{ws}/volumes/{vol}/uploads/{handle}"),
    "get_flag": ("GET", "/api/v1/org/flags/{flag}"),
    "get_foreign_table": ("GET", "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables/{tbl}"),
    "get_git_conflict": ("GET", "/api/v1/w/{ws}/git-copies/{copy}/conflicts/{path}"),
    "get_git_copy": ("GET", "/api/v1/w/{ws}/git-copies/{copy}"),
    "get_git_operation": ("GET", "/api/v1/w/{ws}/git-copies/{copy}/operations/{operation}"),
    "get_home": ("GET", "/api/v1/w/{ws}/home"),
    "get_install_audit_record": ("GET", "/api/v1/org/system/audit/{record}"),
    "get_invitation": ("GET", "/api/v1/auth/invitations/{code}"),
    "get_job": ("GET", "/api/v1/w/{ws}/jobs/{job}"),
    "get_limits": ("GET", "/api/v1/limits"),
    "get_lineage_graph": ("GET", "/api/v1/w/{ws}/lineage/graph"),
    "get_lineage_impact": ("GET", "/api/v1/w/{ws}/lineage/impact"),
    "get_lineage_used_by": ("GET", "/api/v1/w/{ws}/lineage/used-by"),
    "get_me": ("GET", "/api/v1/me"),
    "get_my_capabilities": ("GET", "/api/v1/w/{ws}/me/capabilities"),
    "get_network_allowlist": ("GET", "/api/v1/w/{ws}/network/allowlist"),
    "get_notebook_presence": ("GET", "/api/v1/w/{ws}/notebook-presence/{file}"),
    "get_notebook_session": ("GET", "/api/v1/w/{ws}/notebook-sessions/{session}"),
    "get_object": ("GET", "/api/v1/w/{ws}/objects/{id}"),
    "get_oidc_provider": ("GET", "/api/v1/org/oidc-providers/{provider}"),
    "get_onboarding": ("GET", "/api/v1/w/{ws}/onboarding"),
    "get_operation": ("GET", "/api/v1/w/{ws}/operations/{op}"),
    "get_org_audit_digests": ("GET", "/api/v1/org/audit/digests/{day}"),
    "get_org_audit_record": ("GET", "/api/v1/org/audit/{record}"),
    "get_org_mail": ("GET", "/api/v1/org/mail"),
    "get_org_operation": ("GET", "/api/v1/org/operations/{op}"),
    "get_org_overview": ("GET", "/api/v1/org/overview"),
    "get_org_setting": ("GET", "/api/v1/org/settings/{key}"),
    "get_organization": ("GET", "/api/v1/org"),
    "get_organization_quotas": ("GET", "/api/v1/org/quotas"),
    "get_person": ("GET", "/api/v1/org/people/{person}"),
    "get_pipeline": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}"),
    "get_pipeline_graph": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/graph"),
    "get_pipeline_plan": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/plan"),
    "get_pipeline_triggers": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/triggers"),
    "get_pipeline_update": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}"),
    "get_pipeline_version": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}"),
    "get_platform_keys": ("GET", "/api/v1/auth/keys"),
    "get_project_deployment": ("GET", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}"),
    "get_project_deployment_bundle": ("GET", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle"),
    "get_project_drift": ("GET", "/api/v1/w/{ws}/projects/{project}/targets/{target}/drift"),
    "get_project_target": ("GET", "/api/v1/w/{ws}/projects/{project}/targets/{target}"),
    "get_proposal": ("GET", "/api/v1/w/{ws}/proposals/{proposal}"),
    "get_query": ("GET", "/api/v1/w/{ws}/queries/{query_id}"),
    "get_result_share": ("GET", "/api/v1/w/{ws}/result-shares/{share}"),
    "get_run": ("GET", "/api/v1/w/{ws}/runs/{run}"),
    "get_run_logs": ("GET", "/api/v1/w/{ws}/runs/{run}/logs"),
    "get_sandbox": ("GET", "/api/v1/w/{ws}/sandboxes/{sandbox}"),
    "get_saved_query": ("GET", "/api/v1/w/{ws}/saved-queries/{saved_query}"),
    "get_saved_query_version": ("GET", "/api/v1/w/{ws}/saved-queries/{saved_query}/versions/{number}"),
    "get_schema": ("GET", "/api/v1/w/{ws}/schemas/{sch}"),
    "get_service_principal": ("GET", "/api/v1/org/service-principals/{service_principal}"),
    "get_setup_link": ("GET", "/api/v1/auth/setup/{code}"),
    "get_sign_in_methods": ("GET", "/api/v1/auth/methods"),
    "get_size_advice": ("GET", "/api/v1/w/{ws}/usage/size-advice"),
    "get_statement": ("GET", "/api/v1/w/{ws}/statements/{statement}"),
    "get_statement_result": ("GET", "/api/v1/w/{ws}/statements/{statement}/result"),
    "get_storage_credential": ("GET", "/api/v1/w/{ws}/storage-credentials/{scr}"),
    "get_system_health": ("GET", "/api/v1/org/system/health"),
    "get_table_health": ("GET", "/api/v1/w/{ws}/tables/{id}/health"),
    "get_table_load_preview": ("GET", "/api/v1/w/{ws}/table-loads/{operation}/preview"),
    "get_table_maintenance": ("GET", "/api/v1/w/{ws}/tables/{id}/maintenance"),
    "get_table_stats": ("GET", "/api/v1/w/{ws}/tables/{id}/stats"),
    "get_tag": ("GET", "/api/v1/w/{ws}/tags/{tag}"),
    "get_task_output": ("GET", "/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output"),
    "get_team": ("GET", "/api/v1/org/teams/{team}"),
    "get_trust_roots": ("GET", "/api/v1/w/{ws}/trust-roots.pem"),
    "get_usage": ("GET", "/api/v1/w/{ws}/usage"),
    "get_usage_forecast": ("GET", "/api/v1/w/{ws}/usage/forecast"),
    "get_version": ("GET", "/api/v1/version"),
    "get_volume_credentials": ("POST", "/api/v1/w/{ws}/volumes/{vol}:credentials"),
    "get_webhook": ("GET", "/api/v1/w/{ws}/webhooks/{webhook}"),
    "get_workspace": ("GET", "/api/v1/org/workspaces/{ws}"),
    "get_workspace_flags": ("GET", "/api/v1/w/{ws}/flags"),
    "get_workspace_health": ("GET", "/api/v1/w/{ws}/health"),
    "get_workspace_maintenance": ("GET", "/api/v1/w/{ws}/maintenance"),
    "get_workspace_setting": ("GET", "/api/v1/w/{ws}/settings/{key}"),
    "install_samples": ("POST", "/api/v1/w/{ws}/samples:install"),
    "issue_cli_token": ("POST", "/api/v1/auth/token"),
    "issue_mcp_token": ("POST", "/api/v1/auth/mcp-token"),
    "list_access_requests": ("GET", "/api/v1/w/{ws}/access-requests"),
    "list_agent_credentials": ("GET", "/api/v1/org/agents/{agent}/credentials"),
    "list_agents": ("GET", "/api/v1/org/agents"),
    "list_alert_evaluations": ("GET", "/api/v1/w/{ws}/alerts/{alert}/evaluations"),
    "list_alert_events": ("GET", "/api/v1/w/{ws}/alert-events"),
    "list_alert_rules": ("GET", "/api/v1/w/{ws}/alert-rules"),
    "list_alerts": ("GET", "/api/v1/w/{ws}/alerts"),
    "list_audit_actions": ("GET", "/api/v1/audit/actions"),
    "list_backfills": ("GET", "/api/v1/w/{ws}/jobs/{job}/backfills"),
    "list_backups": ("GET", "/api/v1/org/system/backups"),
    "list_branches": ("GET", "/api/v1/w/{ws}/branches"),
    "list_budgets": ("GET", "/api/v1/w/{ws}/budgets"),
    "list_catalogs": ("GET", "/api/v1/w/{ws}/catalogs"),
    "list_cdc_slots": ("GET", "/api/v1/w/{ws}/cdc/slots"),
    "list_certifications": ("GET", "/api/v1/w/{ws}/certifications"),
    "list_compute_auto_decisions": ("GET", "/api/v1/w/{ws}/computes/{compute}/decisions"),
    "list_compute_events": ("GET", "/api/v1/w/{ws}/computes/{compute}/events"),
    "list_compute_policies": ("GET", "/api/v1/w/{ws}/compute-policies"),
    "list_compute_policy_compliance": ("GET", "/api/v1/w/{ws}/compute-policies/compliance"),
    "list_compute_queries": ("GET", "/api/v1/w/{ws}/computes/{compute}/queries"),
    "list_compute_report_tokens": ("GET", "/api/v1/w/{ws}/computes/{compute}/report-tokens"),
    "list_compute_sessions": ("GET", "/api/v1/w/{ws}/computes/{compute}/sessions"),
    "list_compute_sizes": ("GET", "/api/v1/w/{ws}/compute-sizes"),
    "list_computes": ("GET", "/api/v1/w/{ws}/computes"),
    "list_connection_sessions": ("GET", "/api/v1/w/{ws}/connections/{con}/sessions"),
    "list_connections": ("GET", "/api/v1/w/{ws}/connections"),
    "list_connectors": ("GET", "/api/v1/w/{ws}/connectors"),
    "list_context_items": ("GET", "/api/v1/w/{ws}/context"),
    "list_dashboard_versions": ("GET", "/api/v1/w/{ws}/dashboards/{dashboard}/versions"),
    "list_dashboards": ("GET", "/api/v1/w/{ws}/dashboards"),
    "list_dataset_refreshes": ("GET", "/api/v1/w/{ws}/datasets/{full_name}/refreshes"),
    "list_dropped": ("GET", "/api/v1/w/{ws}/dropped"),
    "list_external_locations": ("GET", "/api/v1/w/{ws}/external-locations"),
    "list_file_versions": ("GET", "/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions"),
    "list_files": ("GET", "/api/v1/w/{ws}/volumes/{vol}/files"),
    "list_flags": ("GET", "/api/v1/org/flags"),
    "list_foreign_tables": ("GET", "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables"),
    "list_git_copies": ("GET", "/api/v1/w/{ws}/git-copies"),
    "list_grants": ("GET", "/api/v1/w/{ws}/grants"),
    "list_job_fires": ("GET", "/api/v1/w/{ws}/jobs/fires"),
    "list_job_versions": ("GET", "/api/v1/w/{ws}/jobs/{job}/versions"),
    "list_jobs": ("GET", "/api/v1/w/{ws}/jobs"),
    "list_kernels": ("GET", "/api/v1/w/{ws}/kernels"),
    "list_members": ("GET", "/api/v1/w/{ws}/members"),
    "list_my_credentials": ("GET", "/api/v1/me/credentials"),
    "list_my_notices": ("GET", "/api/v1/me/notices"),
    "list_my_sessions": ("GET", "/api/v1/me/sessions"),
    "list_my_tokens": ("GET", "/api/v1/me/tokens"),
    "list_objects": ("GET", "/api/v1/w/{ws}/schemas/{sch}/objects"),
    "list_oidc_providers": ("GET", "/api/v1/org/oidc-providers"),
    "list_org_grants": ("GET", "/api/v1/org/grants"),
    "list_org_role_bindings": ("GET", "/api/v1/org/role-bindings"),
    "list_people": ("GET", "/api/v1/org/people"),
    "list_person_owned": ("GET", "/api/v1/org/people/{person}/owned"),
    "list_pipeline_events": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/events"),
    "list_pipeline_updates": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/updates"),
    "list_pipeline_versions": ("GET", "/api/v1/w/{ws}/pipelines/{pipeline}/versions"),
    "list_pipelines": ("GET", "/api/v1/w/{ws}/pipelines"),
    "list_project_deployments": ("GET", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments"),
    "list_project_targets": ("GET", "/api/v1/w/{ws}/projects"),
    "list_proposals": ("GET", "/api/v1/w/{ws}/proposals"),
    "list_queries": ("GET", "/api/v1/w/{ws}/queries"),
    "list_result_shares": ("GET", "/api/v1/w/{ws}/result-shares"),
    "list_role_bindings": ("GET", "/api/v1/w/{ws}/role-bindings"),
    "list_run_events": ("GET", "/api/v1/w/{ws}/runs/{run}/events"),
    "list_run_tasks": ("GET", "/api/v1/w/{ws}/runs/{run}/tasks"),
    "list_runs": ("GET", "/api/v1/w/{ws}/runs"),
    "list_sandboxes": ("GET", "/api/v1/w/{ws}/sandboxes"),
    "list_saved_queries": ("GET", "/api/v1/w/{ws}/saved-queries"),
    "list_saved_query_versions": ("GET", "/api/v1/w/{ws}/saved-queries/{saved_query}/versions"),
    "list_schemas": ("GET", "/api/v1/w/{ws}/catalogs/{cat}/schemas"),
    "list_secrets": ("GET", "/api/v1/w/{ws}/secrets"),
    "list_service_principals": ("GET", "/api/v1/org/service-principals"),
    "list_service_tokens": ("GET", "/api/v1/org/service-principals/{service_principal}/tokens"),
    "list_shared": ("GET", "/api/v1/w/{ws}/shared"),
    "list_storage_credentials": ("GET", "/api/v1/w/{ws}/storage-credentials"),
    "list_table_commits": ("GET", "/api/v1/w/{ws}/tables/{id}/commits"),
    "list_tag_assignments": ("GET", "/api/v1/w/{ws}/tags/{tag}/assignments"),
    "list_tag_policies": ("GET", "/api/v1/w/{ws}/tags/{tag}/policies"),
    "list_tags": ("GET", "/api/v1/w/{ws}/tags"),
    "list_tasks_of_runs": ("GET", "/api/v1/w/{ws}/runs/tasks"),
    "list_team_members": ("GET", "/api/v1/org/teams/{team}/members"),
    "list_teams": ("GET", "/api/v1/org/teams"),
    "list_trust_rules": ("GET", "/api/v1/org/service-principals/{service_principal}/trust-rules"),
    "list_webhook_deliveries": ("GET", "/api/v1/w/{ws}/webhooks/{webhook}/deliveries"),
    "list_webhooks": ("GET", "/api/v1/w/{ws}/webhooks"),
    "list_workspace_agents": ("GET", "/api/v1/w/{ws}/agents"),
    "list_workspace_quotas": ("GET", "/api/v1/w/{ws}/quotas"),
    "list_workspaces": ("GET", "/api/v1/org/workspaces"),
    "load_table": ("POST", "/api/v1/w/{ws}/table-loads"),
    "lookup_name": ("GET", "/api/v1/w/{ws}/lookup"),
    "make_project_suffix": ("POST", "/api/v1/w/{ws}/projects:suffix"),
    "move_file": ("POST", "/api/v1/w/{ws}/volumes/{vol}/files/{path}:move"),
    "mute_table_stats": ("PUT", "/api/v1/w/{ws}/tables/{id}/stats/mute"),
    "patch_catalog": ("PATCH", "/api/v1/w/{ws}/catalogs/{cat}"),
    "patch_object": ("PATCH", "/api/v1/w/{ws}/objects/{id}"),
    "patch_schema": ("PATCH", "/api/v1/w/{ws}/schemas/{sch}"),
    "patch_secret": ("PATCH", "/api/v1/w/{ws}/secrets/{id}"),
    "pause_job": ("POST", "/api/v1/w/{ws}/jobs/{job}:pause"),
    "pause_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:pause"),
    "plan_project_deployment": ("POST", "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan"),
    "preview_job_fires": ("GET", "/api/v1/w/{ws}/jobs/fires/preview"),
    "pull_git_copy": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:pull"),
    "purge_catalog": ("POST", "/api/v1/w/{ws}/catalogs/{cat}:purge"),
    "purge_object": ("POST", "/api/v1/w/{ws}/objects/{id}:purge"),
    "purge_schema": ("POST", "/api/v1/w/{ws}/schemas/{sch}:purge"),
    "push_git_copy": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:push"),
    "put_network_allowlist": ("PUT", "/api/v1/w/{ws}/network/allowlist"),
    "put_project_bundle": ("PUT", "/api/v1/w/{ws}/projects/{project}/bundles/{version}"),
    "reactivate_person": ("POST", "/api/v1/org/people/{person}:reactivate"),
    "reactivate_service_principal": ("POST", "/api/v1/org/service-principals/{service_principal}:reactivate"),
    "read_file": ("GET", "/api/v1/w/{ws}/volumes/{vol}/files/{path}"),
    "read_git_status": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:status"),
    "read_result_share": ("GET", "/api/v1/w/{ws}/result-shares/{share}/rows"),
    "refresh_catalog": ("POST", "/api/v1/w/{ws}/catalogs/{cat}:refresh"),
    "regenerate_my_recovery_codes": ("POST", "/api/v1/me/credentials/recovery:regenerate"),
    "register_mcp_client": ("POST", "/api/v1/auth/clients"),
    "reinvite_person": ("POST", "/api/v1/org/people/{person}:reinvite"),
    "reject_proposal": ("POST", "/api/v1/w/{ws}/proposals/{proposal}:reject"),
    "release_notebook_presence": ("DELETE", "/api/v1/w/{ws}/notebook-presence/{file}"),
    "remove_agent": ("DELETE", "/api/v1/w/{ws}/agents/{agent}"),
    "remove_certification": ("DELETE", "/api/v1/w/{ws}/objects/{type}/{id}/certification"),
    "remove_grants": ("DELETE", "/api/v1/w/{ws}/grants"),
    "remove_member": ("DELETE", "/api/v1/w/{ws}/members/{principal}"),
    "remove_org_grants": ("DELETE", "/api/v1/org/grants"),
    "remove_team_member": ("DELETE", "/api/v1/org/teams/{team}/members/{principal}"),
    "rename_my_credential": ("POST", "/api/v1/me/credentials/{credential}:rename"),
    "rename_object": ("POST", "/api/v1/w/{ws}/objects/{id}:rename"),
    "repair_run": ("POST", "/api/v1/w/{ws}/runs/{run}:repair"),
    "report_compute_events": ("POST", "/api/v1/w/{ws}/computes/{compute}/events:report"),
    "reset_person_credentials": ("POST", "/api/v1/org/people/{person}:reset-credentials"),
    "reset_person_second_step": ("POST", "/api/v1/org/people/{person}:reset-second-step"),
    "resize_compute": ("POST", "/api/v1/w/{ws}/computes/{compute}:resize"),
    "resolve_git_conflict": ("POST", "/api/v1/w/{ws}/git-copies/{copy}:resolve"),
    "restart_compute": ("POST", "/api/v1/w/{ws}/computes/{compute}:restart"),
    "restore_dashboard": ("POST", "/api/v1/w/{ws}/dashboards/{dashboard}:restore"),
    "restore_file": ("POST", "/api/v1/w/{ws}/volumes/{vol}/files/{path}:restore"),
    "restore_onboarding": ("POST", "/api/v1/w/{ws}/onboarding:restore"),
    "restore_saved_query": ("POST", "/api/v1/w/{ws}/saved-queries/{saved_query}:restore"),
    "restore_workspace": ("POST", "/api/v1/org/workspaces/{ws}:restore"),
    "resume_agent": ("POST", "/api/v1/org/agents/{agent}:resume"),
    "resume_job": ("POST", "/api/v1/w/{ws}/jobs/{job}:resume"),
    "resume_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:resume"),
    "resume_pipeline_deploy": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:resume-deploy"),
    "retry_workspace": ("POST", "/api/v1/org/workspaces/{ws}:retry"),
    "revoke_compute_report_token": ("DELETE", "/api/v1/w/{ws}/computes/{compute}/report-tokens/{token}"),
    "revoke_my_sessions": ("POST", "/api/v1/me/sessions:revoke-all"),
    "revoke_person_sessions": ("POST", "/api/v1/org/people/{person}/sessions:revoke-all"),
    "rotate_connection": ("POST", "/api/v1/w/{ws}/connections/{con}:rotate"),
    "rotate_secret": ("POST", "/api/v1/w/{ws}/secrets/{id}:rotate"),
    "run_dashboard": ("POST", "/api/v1/w/{ws}/dashboards/{dashboard}:run"),
    "run_job": ("POST", "/api/v1/w/{ws}/jobs/{job}:run"),
    "run_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:run"),
    "run_statement": ("POST", "/api/v1/w/{ws}/statements"),
    "search_audit": ("GET", "/api/v1/w/{ws}/audit"),
    "search_install_audit": ("GET", "/api/v1/org/system/audit"),
    "search_names": ("GET", "/api/v1/w/{ws}/search"),
    "search_org_audit": ("GET", "/api/v1/org/audit"),
    "send_product_events": ("POST", "/api/v1/me/product-events"),
    "set_certification": ("PUT", "/api/v1/w/{ws}/objects/{type}/{id}/certification"),
    "set_flag_rule": ("PUT", "/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}"),
    "set_org_mail": ("PUT", "/api/v1/org/mail"),
    "set_org_role_binding": ("PUT", "/api/v1/org/role-bindings/{principal}"),
    "set_org_setting": ("PUT", "/api/v1/org/settings/{key}"),
    "set_organization_quotas": ("PUT", "/api/v1/org/quotas"),
    "set_pipeline_triggers": ("PUT", "/api/v1/w/{ws}/pipelines/{pipeline}/triggers"),
    "set_role_binding": ("PUT", "/api/v1/w/{ws}/role-bindings/{principal}"),
    "set_table_maintenance": ("PUT", "/api/v1/w/{ws}/tables/{id}/maintenance"),
    "set_workspace_maintenance": ("PUT", "/api/v1/w/{ws}/maintenance"),
    "set_workspace_quota": ("PUT", "/api/v1/w/{ws}/quotas/{quota}/{holder}"),
    "set_workspace_setting": ("PUT", "/api/v1/w/{ws}/settings/{key}"),
    "setup": ("POST", "/api/v1/auth/setup"),
    "sign_in_oidc_begin": ("POST", "/api/v1/auth/oidc/{provider}:begin"),
    "sign_in_oidc_callback": ("GET", "/api/v1/auth/oidc/{provider}/callback"),
    "sign_in_passkey_begin": ("POST", "/api/v1/auth/passkey:begin"),
    "sign_in_passkey_finish": ("POST", "/api/v1/auth/passkey:finish"),
    "sign_in_password": ("POST", "/api/v1/auth/password"),
    "sign_in_totp": ("POST", "/api/v1/auth/totp"),
    "sign_out": ("POST", "/api/v1/auth/sign-out"),
    "start_compute": ("POST", "/api/v1/w/{ws}/computes/{compute}:start"),
    "start_device_sign_in": ("POST", "/api/v1/auth/device"),
    "start_file_upload": ("POST", "/api/v1/w/{ws}/volumes/{vol}/files:upload"),
    "stop_compute": ("POST", "/api/v1/w/{ws}/computes/{compute}:stop"),
    "stop_kernel": ("POST", "/api/v1/w/{ws}/notebook-sessions/{session}/kernels/{kernel}:stop"),
    "stop_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:stop"),
    "stop_sandbox": ("POST", "/api/v1/w/{ws}/sandboxes/{sandbox}:stop"),
    "suspend_agent": ("POST", "/api/v1/org/agents/{agent}:suspend"),
    "switch_notebook_compute": ("PATCH", "/api/v1/w/{ws}/notebook-sessions/{session}"),
    "test_connection": ("POST", "/api/v1/w/{ws}/connections/{con}:test"),
    "test_network_allowlist": ("POST", "/api/v1/w/{ws}/network/allowlist:test"),
    "test_oidc_provider": ("POST", "/api/v1/org/oidc-providers/{provider}:test"),
    "test_org_mail": ("POST", "/api/v1/org/mail:test"),
    "transfer_agent": ("POST", "/api/v1/org/agents/{agent}:transfer"),
    "transfer_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:transfer"),
    "unassign_tag": ("DELETE", "/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}"),
    "undelete_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:undelete"),
    "undrop_catalog": ("POST", "/api/v1/w/{ws}/catalogs/{cat}:undrop"),
    "undrop_object": ("POST", "/api/v1/w/{ws}/objects/{id}:undrop"),
    "undrop_schema": ("POST", "/api/v1/w/{ws}/schemas/{sch}:undrop"),
    "unmute_table_stats": ("DELETE", "/api/v1/w/{ws}/tables/{id}/stats/mute"),
    "unwatch_cdc_slot": ("DELETE", "/api/v1/w/{ws}/connections/{con}/slots/{slot}"),
    "update_agent": ("PATCH", "/api/v1/org/agents/{agent}"),
    "update_agent_limits": ("PUT", "/api/v1/w/{ws}/agents/{agent}/limits"),
    "update_agent_settings": ("PUT", "/api/v1/w/{ws}/settings/agents"),
    "update_alert": ("PATCH", "/api/v1/w/{ws}/alerts/{alert}"),
    "update_alert_rule": ("PATCH", "/api/v1/w/{ws}/alert-rules/{rule}"),
    "update_backup_schedule": ("PUT", "/api/v1/org/system/backup-schedule"),
    "update_budget": ("PATCH", "/api/v1/w/{ws}/budgets/{budget}"),
    "update_compute": ("PATCH", "/api/v1/w/{ws}/computes/{compute}"),
    "update_compute_policy": ("PATCH", "/api/v1/w/{ws}/compute-policies/{policy}"),
    "update_connection": ("PATCH", "/api/v1/w/{ws}/connections/{con}"),
    "update_context_item": ("PUT", "/api/v1/w/{ws}/context/{item}"),
    "update_dashboard": ("PATCH", "/api/v1/w/{ws}/dashboards/{dashboard}"),
    "update_external_location": ("PATCH", "/api/v1/w/{ws}/external-locations/{xlc}"),
    "update_flag": ("PATCH", "/api/v1/org/flags/{flag}"),
    "update_job": ("PATCH", "/api/v1/w/{ws}/jobs/{job}"),
    "update_me": ("PATCH", "/api/v1/me"),
    "update_oidc_provider": ("PATCH", "/api/v1/org/oidc-providers/{provider}"),
    "update_organization": ("PATCH", "/api/v1/org"),
    "update_person": ("PATCH", "/api/v1/org/people/{person}"),
    "update_pipeline": ("PATCH", "/api/v1/w/{ws}/pipelines/{pipeline}"),
    "update_saved_query": ("PATCH", "/api/v1/w/{ws}/saved-queries/{saved_query}"),
    "update_service_principal": ("PATCH", "/api/v1/org/service-principals/{service_principal}"),
    "update_storage_credential": ("PATCH", "/api/v1/w/{ws}/storage-credentials/{scr}"),
    "update_tag": ("PATCH", "/api/v1/w/{ws}/tags/{tag}"),
    "update_team": ("PATCH", "/api/v1/org/teams/{team}"),
    "update_webhook": ("PATCH", "/api/v1/w/{ws}/webhooks/{webhook}"),
    "update_workspace": ("PATCH", "/api/v1/org/workspaces/{ws}"),
    "validate_pipeline": ("POST", "/api/v1/w/{ws}/pipelines/{pipeline}:validate"),
    "watch_cdc_slot": ("POST", "/api/v1/w/{ws}/connections/{con}/slots"),
    "withdraw_proposal": ("POST", "/api/v1/w/{ws}/proposals/{proposal}:withdraw"),
}
