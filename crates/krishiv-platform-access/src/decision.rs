// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The access decision over what the store read (queue row ID1-6 part 1): `decide(subject, path, grants, verb)`,
//! with no I/O, so the store read, the batch form and the cache sit around it.
//!
//! **What it is given.** The principal ([`Subject`]: its state, its teams, whether it holds `org_admin`, the
//! workspace roles bound to it or to one of its teams); the object's path from its workspace down ([`Node`]s:
//! kind, id, owner), so the ancestors of `path[d]` are `path[..d]`; and the grant rows on the nodes of that path
//! whose grantee is the principal or one of its teams ([`GrantRow`]).
//!
//! **The rule.** A *holder* is the principal or one of its teams.
//! 1. A principal that is not `active` is denied before any grant is read (section 4 rule 4, its first step);
//!    the decision names the state and has no chain.
//! 2. **Flow (grants flow down the tree, `catalog.md` section 5.1 "for the verbs that make sense on the
//!    child").** A row of verb `V` on `path[a]` gives `V` on `path[a]` itself, and on a node `path[d]` below it
//!    when `V` is one of that node's verbs (access model section 4a, [`Kind::takes`]) or `MANAGE`; three verbs
//!    never flow: `CREATE <kind>` (catalog-model section 5), `RUN CODE` (the workspace's only) and `USE` on the
//!    workspace (membership; a member does not see every catalog by it).
//! 3. **Roles** are rights on the workspace (access model section 5): `viewer` holds `USE` on the workspace and on its catalogs (not foreign
//!    catalogs, and no schema: the "why can't I?" example of section 7) and `RUN` on its computes; `operator` that and `CREATE CATALOG`,
//!    `CREATE COMPUTE`, `CREATE JOB`, `CREATE BRANCH`, `CREATE SAVED QUERY`, `CREATE DASHBOARD` on the workspace and `RUN` on its jobs; `admin` `MANAGE` on the workspace, which flows to everything in
//!    it. A workspace member with no role holds `USE` on the workspace only, and so does everyone in an active team
//!    that is a member. **A person's own role counts only while it is a member itself**: a `role_bindings` row bound to
//!    a person with no `workspace_members` row of its own gives nothing, also when a team of it is a member (a team's
//!    role still gives it to the team's members, as the spec allows). A deactivated team gives nothing at all. A
//!    service principal or an agent needs no membership and holds its own roles as they are. *(The reading of
//!    "shared catalog" and "shared compute" as every catalog and every compute of the workspace is mine)*
//! 4. **Ownership** (an `owner_id` column, the principal itself) is `MANAGE` on the owned node, which flows.
//! 5. **`MANAGE` covers every verb below it** (rule 3 of section 4), **with two exceptions** (access model
//!    section 6): `WRITE` on a node in a foreign catalog is held only by a `WRITE` row on a node strictly inside
//!    that foreign catalog (a schema or a table of it), never through `MANAGE` of any source; and `RUN CODE` is
//!    held only by a row on the workspace whose grantee is the principal itself ("granted by name"), never
//!    through `MANAGE`, a role or a team.
//! 6. **The organization admin** holds `USE` and `MANAGE` on every node of a workspace of its organization, and
//!    its `MANAGE` covers no other verb: it manages the workspace (members, roles, settings, grants) and has no
//!    data right (section 4 rule 2), as `decide::RoleCheck` (ID1-6a) gave it.
//! 7. **Hidden means absent (rule 5).** `path[d]` is visible when the principal holds some verb on it and `USE`
//!    on every node above it. A decision on a node that is not visible is [`Outcome::Hidden`] (`404`); on a
//!    visible node without the verb [`Outcome::Denied`] (`403`).
//! 8. **Never an agent's** (at use; queue row X6 / AM-T6). For a principal of kind `agent` the decision counts
//!    no `MANAGE` (by a row, ownership, the `admin` role or the organization admin), no `WRITE` (Q-AM1: none
//!    until the engine knows the kind, AGN4), no `CREATE`, no `READ` of a secret, no `operator` or `admin` role and no
//!    team (its rows and roles), whatever the store holds: a grant written before the grant-time refusal, or a row
//!    the store kept, gives nothing. What is left is its own rows of the other verbs, its own `viewer` role and
//!    membership. A right refused this way is a missing link.
//! 9. **A grant on a tag** (design `platform-id2-governed-tags.md` section 3). A `READ` row on a governed tag, held by
//!    a holder, counts as a `READ` row on each node of the path that carries the tag ([`GrantRow::tag`]), and flows
//!    from there by rule 2. It gives no other verb, and nothing above the carrier: the `USE` of the nodes above it
//!    is still each to be held.
//!
//! **The chain** names, top down, how each node above the object is held with `USE` and then how the object is
//! held with the verb ([`Link`]: the node the right is about, the node the row or the role sits on, and how it is
//! held). A denial or a hidden object ends the chain at the first missing link ([`How::Missing`]), so `access
//! explain` names the missing `USE` (section 7). Which source a link names, when several give the right, is
//! fixed: the verb's own row (the nearest node first; on one node the principal's before a team's, and a row of the
//! node before one of a tag on it), then the principal's
//! roles, then `MANAGE` by a row, by ownership, then the admin role, then the organization admin. **What has no end
//! comes before every grant with one** ([`GrantRow::expires_at`]): the chain names a grant that ends only when
//! nothing permanent gives the right, so the end it shows is one the principal will notice.

use jiff::Timestamp;
use uuid::Uuid;

/// A kind of node in a workspace's tree (access model section 4a; `catalog.md` section 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// The workspace, the root of every path.
    Workspace,
    /// A catalog.
    Catalog,
    /// A foreign catalog (as a catalog, and rule 5's first exception).
    ForeignCatalog,
    /// A schema.
    Schema,
    /// A table.
    Table,
    /// A view.
    View,
    /// A metric view.
    MetricView,
    /// A materialized view.
    MaterializedView,
    /// A streaming table.
    StreamingTable,
    /// A volume.
    Volume,
    /// A folder of a volume, by its path: a child of the volume, or of a folder above it.
    VolumePath,
    /// A function.
    Function,
    /// A secret.
    Secret,
    /// A connection.
    Connection,
    /// A storage credential.
    StorageCredential,
    /// An external location.
    ExternalLocation,
    /// A compute.
    Compute,
    /// A job.
    Job,
    /// A pipeline.
    Pipeline,
    /// A deployment.
    Deployment,
    /// An alert.
    Alert,
    /// An app.
    App,
    /// A project (what `krishiv deploy` deploys): its targets have owners, so it takes no verb but `MANAGE`.
    Project,
    /// A zero-copy branch: the kind of `CREATE BRANCH` on the workspace. A branch holds no grants of its own.
    Branch,
    /// A saved query: the kind of `CREATE SAVED_QUERY` on the workspace. It holds no grants of its own.
    SavedQuery,
    /// A dashboard: the kind of `CREATE DASHBOARD` on the workspace. It holds no grants of its own.
    Dashboard,
    /// A governed tag (`tags`): a workspace object, a sibling of catalogs. `USE` sees it, `WRITE` assigns it, and
    /// `READ` on it is a tag-based grant; `READ` and `WRITE` are granted on the tag itself and never flow to it.
    Tag,
}

impl Kind {
    /// Every kind, in declaration order.
    pub const ALL: [Kind; 27] = [
        Kind::Workspace,
        Kind::Catalog,
        Kind::ForeignCatalog,
        Kind::Schema,
        Kind::Table,
        Kind::View,
        Kind::MetricView,
        Kind::MaterializedView,
        Kind::StreamingTable,
        Kind::Volume,
        Kind::VolumePath,
        Kind::Function,
        Kind::Secret,
        Kind::Connection,
        Kind::StorageCredential,
        Kind::ExternalLocation,
        Kind::Compute,
        Kind::Job,
        Kind::Pipeline,
        Kind::Deployment,
        Kind::Alert,
        Kind::App,
        Kind::Project,
        Kind::Branch,
        Kind::SavedQuery,
        Kind::Dashboard,
        Kind::Tag,
    ];

    /// The kind's wire word (`grants.object_type`).
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Kind::Workspace => "workspace",
            Kind::Catalog => "catalog",
            Kind::ForeignCatalog => "foreign_catalog",
            Kind::Schema => "schema",
            Kind::Table => "table",
            Kind::View => "view",
            Kind::MetricView => "metric_view",
            Kind::MaterializedView => "materialized_view",
            Kind::StreamingTable => "streaming_table",
            Kind::Volume => "volume",
            Kind::VolumePath => "volume_path",
            Kind::Function => "function",
            Kind::Secret => "secret",
            Kind::Connection => "connection",
            Kind::StorageCredential => "storage_credential",
            Kind::ExternalLocation => "external_location",
            Kind::Compute => "compute",
            Kind::Job => "job",
            Kind::Pipeline => "pipeline",
            Kind::Deployment => "deployment",
            Kind::Alert => "alert",
            Kind::App => "app",
            Kind::Project => "project",
            Kind::Branch => "branch",
            Kind::SavedQuery => "saved_query",
            Kind::Dashboard => "dashboard",
            Kind::Tag => "tag",
        }
    }

    /// The kind of a wire word; `None` for a word that names none.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.word() == word)
    }

    /// Whether a row of `verb` on a node above flows to a node of this kind (rule 2): the verbs of the kind in
    /// access model section 4a, and `MANAGE`. `CREATE` and `RUN CODE` never flow, whatever the kind.
    #[must_use]
    pub const fn takes(self, verb: Verb) -> bool {
        match verb {
            Verb::Manage => true,
            Verb::Create(_) | Verb::RunCode => false,
            Verb::Use => matches!(
                self,
                Kind::Workspace
                    | Kind::Catalog
                    | Kind::ForeignCatalog
                    | Kind::Schema
                    | Kind::Connection
                    | Kind::StorageCredential
                    | Kind::ExternalLocation
                    | Kind::Tag
            ),
            Verb::Read => matches!(
                self,
                Kind::Table
                    | Kind::View
                    | Kind::MetricView
                    | Kind::MaterializedView
                    | Kind::StreamingTable
                    | Kind::Volume
                    | Kind::VolumePath
                    | Kind::Secret
                    | Kind::Job
                    | Kind::Pipeline
                    | Kind::Deployment
                    | Kind::Alert
                    | Kind::App
            ),
            // `WRITE` on a tag assigns it (design `platform-id2-governed-tags.md` section 2); no role gives it and
            // a workspace holds none, so it reaches a tag only from a row on the tag.
            Verb::Write => matches!(
                self,
                Kind::Table
                    | Kind::StreamingTable
                    | Kind::Volume
                    | Kind::VolumePath
                    | Kind::Job
                    | Kind::Pipeline
                    | Kind::Alert
                    | Kind::Tag
            ),
            Verb::Run => matches!(
                self,
                Kind::MaterializedView
                    | Kind::Function
                    | Kind::Compute
                    | Kind::Job
                    | Kind::Pipeline
                    | Kind::App
            ),
        }
    }
}

/// Whether rule 8 keeps `verb` on an object of `kind` from an agent: `MANAGE`, `WRITE`, `CREATE` of every kind (who
/// makes an object owns it) and a secret's `READ`. The
/// decision counts no such right of an agent at use, and [`crate::write::grant_write`] refuses to grant one (both
/// halves).
#[must_use]
pub const fn never_an_agents(verb: Verb, kind: Kind) -> bool {
    matches!(verb, Verb::Manage | Verb::Write | Verb::Create(_))
        || (matches!(verb, Verb::Read) && matches!(kind, Kind::Secret))
}

/// A verb (access model section 4). `CREATE` carries the kind it creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verb {
    /// `USE`: see and enter.
    Use,
    /// `READ`.
    Read,
    /// `WRITE`.
    Write,
    /// `RUN`.
    Run,
    /// `RUN CODE`, on the workspace only.
    RunCode,
    /// `CREATE <kind>`.
    Create(Kind),
    /// `MANAGE`.
    Manage,
}

/// A workspace role (`role_bindings.role`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// `viewer`.
    Viewer,
    /// `operator`.
    Operator,
    /// `admin`.
    Admin,
}

impl Role {
    /// The role's word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }

    /// Whether the role gives `verb` on `node`, a node of the workspace (`root`: it is the workspace), rule 3.
    /// The admin's `MANAGE` is given here on every node, since it flows from the workspace to all of them.
    #[must_use]
    pub const fn gives(self, verb: Verb, kind: Kind) -> bool {
        let viewer = match verb {
            Verb::Use => matches!(kind, Kind::Workspace | Kind::Catalog),
            Verb::Run => matches!(kind, Kind::Compute),
            _ => false,
        };
        match self {
            Role::Viewer => viewer,
            Role::Operator => {
                viewer
                    || matches!(
                        (verb, kind),
                        (
                            Verb::Create(
                                Kind::Catalog
                                    | Kind::Compute
                                    | Kind::Job
                                    | Kind::Branch
                                    | Kind::SavedQuery
                                    | Kind::Dashboard
                            ),
                            Kind::Workspace
                        ) | (Verb::Run, Kind::Job)
                    )
            }
            Role::Admin => matches!(verb, Verb::Manage),
        }
    }
}

/// A principal's state (`principals.state`); `Absent` when no row has its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// `active`.
    Active,
    /// `pending`: invited, not yet signed in.
    Pending,
    /// `deactivated`.
    Deactivated,
    /// No principal has the id (removed).
    Absent,
}

impl State {
    /// The state's word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            State::Active => "active",
            State::Pending => "pending",
            State::Deactivated => "deactivated",
            State::Absent => "removed",
        }
    }
}

/// The principal a decision is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// Its id.
    pub id: Uuid,
    /// Its state.
    pub state: State,
    /// The active teams it is in: a deactivated one gives nothing.
    pub teams: Vec<Uuid>,
    /// It holds `org_admin` in the workspace's organization.
    pub org_admin: bool,
    /// It is a member of the workspace (`workspace_members`), itself or through one of `teams`.
    pub member: bool,
    /// It is a member itself: what a person's own roles need (rule 3). Never `true` with `member` `false`.
    pub own_member: bool,
    /// The workspace roles bound to it or to one of its teams: the role and the holder it is bound to.
    pub roles: Vec<(Role, Uuid)>,
    /// Its kind is `agent` (rule 8).
    pub agent: bool,
    /// Its kind is `person`: a role bound to the person itself counts only while it is a member itself (rule 3).
    pub person: bool,
}

impl Subject {
    /// What rule 8 leaves of an agent: no team (nor a membership through one), no organization admin, its own `viewer`
    /// role only.
    fn as_agent(&self) -> Subject {
        Subject {
            id: self.id,
            state: self.state,
            teams: Vec::new(),
            org_admin: false,
            member: self.own_member,
            own_member: self.own_member,
            roles: self
                .roles
                .iter()
                .copied()
                .filter(|(role, holder)| *role == Role::Viewer && *holder == self.id)
                .collect(),
            agent: true,
            person: false,
        }
    }

    /// Rule 3's membership half: a person who is not a member itself keeps the roles of its teams only.
    fn without_own_roles(&self) -> Subject {
        Subject {
            roles: self
                .roles
                .iter()
                .copied()
                .filter(|(_, holder)| *holder != self.id)
                .collect(),
            ..self.clone()
        }
    }

    fn holds_as(&self, holder: Uuid) -> Option<How> {
        if holder == self.id {
            Some(How::Direct)
        } else if self.teams.contains(&holder) {
            Some(How::Team(holder))
        } else {
            None
        }
    }
}

/// A node of an object's path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Node {
    /// Its kind; `path[0]` is the workspace.
    pub kind: Kind,
    /// Its id (`grants.object_id`).
    pub id: String,
    /// Its owner (`owner_id`), if it has one.
    pub owner: Option<Uuid>,
}

/// The [`Kind::VolumePath`] nodes of `path` inside the volume `volume` (its id), outermost first: one for every
/// folder the path goes through, the path's own folder too when it ends with `/`. A grant on a folder is a row on
/// its node, so it reaches everything below by the same rule as any other parent.
pub fn folder_nodes(volume: &str, path: &str) -> impl Iterator<Item = Node> {
    path.match_indices('/').map(move |(slash, _)| Node {
        kind: Kind::VolumePath,
        id: format!("{volume}/{}", &path[..=slash]),
        owner: None,
    })
}

/// A grant row on a node of the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantRow {
    /// The index of the node in the path.
    pub at: usize,
    /// The verb, with the kind for `CREATE`.
    pub verb: Verb,
    /// The grantee.
    pub grantee: Uuid,
    /// When the grant ends; `None` for one without an end. The decision does not compare it with a clock: a row past
    /// its end is never read (the store's policy hides it). It orders the sources and is carried to the [`Link`].
    pub expires_at: Option<Timestamp>,
    /// The governed tag the row is on, when it is a grant on a tag that the node carries (rule 9); `None` for a row
    /// on the node itself.
    pub tag: Option<Uuid>,
}

/// Whether a grant row of `row_verb` on `path[at]` reaches `path[on]` (rule 2, and rule 5's exceptions for
/// `WRITE` in a foreign catalog and `RUN CODE`): the one reach rule, which the decision and the grants listing's
/// "inherited from" rows both take. A `USE` row on the workspace never flows; a `WRITE` row at or above a foreign
/// catalog does not reach a node inside it.
#[must_use]
pub fn a_row_reaches(path: &[Node], at: usize, on: usize, row_verb: Verb) -> bool {
    let foreign = path
        .iter()
        .position(|node| node.kind == Kind::ForeignCatalog);
    reaches(path, foreign, at, on, row_verb, How::Direct)
}

fn reaches(
    path: &[Node],
    foreign: Option<usize>,
    at: usize,
    on: usize,
    row_verb: Verb,
    how: How,
) -> bool {
    let (Some(above), Some(below)) = (path.get(at), path.get(on)) else {
        return false;
    };
    if at > on {
        return false;
    }
    if row_verb == Verb::RunCode && (how != How::Direct || above.kind != Kind::Workspace) {
        return false;
    }
    if row_verb == Verb::Write
        && let Some(foreign) = foreign
        && on > foreign
        && at <= foreign
    {
        return false;
    }
    if at == on {
        return true;
    }
    if row_verb == Verb::Use && above.kind == Kind::Workspace {
        return false;
    }
    below.kind.takes(row_verb)
}

/// How a link's right is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// A row whose grantee is the principal.
    Direct,
    /// A row whose grantee is this team of the principal.
    Team(Uuid),
    /// A `READ` row on a governed tag that the node carries (rule 9), whose grantee is the principal (`team` is
    /// `None`) or this team of it.
    Tag {
        /// The tag.
        tag: Uuid,
        /// The team that holds the grant on the tag.
        team: Option<Uuid>,
    },
    /// This workspace role, bound to the principal (`None`) or to this team of it.
    Role(Role, Option<Uuid>),
    /// The principal owns the node the link sits on.
    Owner,
    /// The principal is the organization's admin (rule 6).
    OrganizationAdmin,
    /// Membership of the workspace (`USE` on it).
    Member,
    /// Nothing gives it.
    Missing,
}

/// One link of a chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// The index of the node the right is about.
    pub on: usize,
    /// The verb held there: `USE` for a node above the object, the decided verb on the object. A link held
    /// through `MANAGE` names `MANAGE`.
    pub verb: Verb,
    /// The index of the node the row, the role or the ownership sits on (`on` for a missing link).
    pub at: usize,
    /// How it is held.
    pub how: How,
    /// When the grant row that gives it ends; `None` for a row without an end and for every other way of holding.
    pub expires_at: Option<Timestamp>,
}

/// What a decision answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Allowed.
    Allowed,
    /// The object is visible and the verb is not held: `403`.
    Denied,
    /// The object is not visible to the principal: `404`.
    Hidden,
    /// The principal is not active (rule 1); the state it is in.
    Inactive(State),
}

/// A decision and its chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The outcome.
    pub outcome: Outcome,
    /// The chain (empty for [`Outcome::Inactive`] and for an empty path).
    pub chain: Vec<Link>,
}

/// The decision of `verb` on `path`'s last node for `subject` (the module doc's rule). `grants` may hold rows of
/// other grantees and on other nodes; rows whose `at` is outside the path are ignored. An empty path is
/// [`Outcome::Hidden`].
#[must_use]
pub fn decide(subject: &Subject, path: &[Node], grants: &[GrantRow], verb: Verb) -> Decision {
    if subject.state != State::Active {
        return Decision {
            outcome: Outcome::Inactive(subject.state),
            chain: Vec::new(),
        };
    }
    let Some(object) = path.len().checked_sub(1) else {
        return Decision {
            outcome: Outcome::Hidden,
            chain: Vec::new(),
        };
    };
    let narrowed;
    let subject = if subject.agent {
        narrowed = subject.as_agent();
        &narrowed
    } else if subject.person && !subject.own_member {
        narrowed = subject.without_own_roles();
        &narrowed
    } else {
        subject
    };
    let held = Held::new(subject, path, grants);
    let mut chain = Vec::with_capacity(path.len());
    for (above, node) in path.iter().enumerate().take(object) {
        // A volume and its folders are not entered with `USE`: a grant on a folder needs none on them.
        if matches!(node.kind, Kind::Volume | Kind::VolumePath) {
            continue;
        }
        match held.source(above, Verb::Use) {
            Some(link) => chain.push(link),
            None => {
                chain.push(missing(above, Verb::Use));
                return Decision {
                    outcome: Outcome::Hidden,
                    chain,
                };
            }
        }
    }
    if let Some(link) = held.source(object, verb) {
        chain.push(link);
        return Decision {
            outcome: Outcome::Allowed,
            chain,
        };
    }
    chain.push(missing(object, verb));
    let visible = held.any(object);
    Decision {
        outcome: if visible {
            Outcome::Denied
        } else {
            Outcome::Hidden
        },
        chain,
    }
}

const fn missing(on: usize, verb: Verb) -> Link {
    Link {
        on,
        verb,
        at: on,
        how: How::Missing,
        expires_at: None,
    }
}

/// The verbs `any` asks for besides the `CREATE` rows: holding one of them makes a node visible.
const PROBE_VERBS: [Verb; 6] = [
    Verb::Use,
    Verb::Read,
    Verb::Write,
    Verb::Run,
    Verb::RunCode,
    Verb::Manage,
];

/// One row the subject holds.
#[derive(Debug, Clone, Copy)]
struct HeldRow {
    at: usize,
    how: How,
    verb: Verb,
    expires_at: Option<Timestamp>,
}

/// The rows of the principal and its teams, sorted for the fixed choice of source.
struct Held<'a> {
    subject: &'a Subject,
    path: &'a [Node],
    /// The rows the subject holds, nearest node first, the principal's before a team's, a tag's last.
    rows: Vec<HeldRow>,
    /// Index of the first foreign catalog on the path, if any.
    foreign: Option<usize>,
}

impl<'a> Held<'a> {
    fn new(subject: &'a Subject, path: &'a [Node], grants: &[GrantRow]) -> Self {
        let mut rows: Vec<HeldRow> = grants
            .iter()
            .filter(|row| row.at < path.len())
            .filter(|row| {
                !(subject.agent && matches!(row.verb, Verb::Manage | Verb::Write | Verb::Create(_)))
            })
            // Rule 9: a grant on a tag gives `READ` and nothing else.
            .filter(|row| row.tag.is_none() || row.verb == Verb::Read)
            .filter_map(|row| {
                subject.holds_as(row.grantee).map(|how| HeldRow {
                    at: row.at,
                    how: match (row.tag, how) {
                        (None, how) => how,
                        (Some(tag), How::Team(team)) => How::Tag {
                            tag,
                            team: Some(team),
                        },
                        (Some(tag), _) => How::Tag { tag, team: None },
                    },
                    verb: row.verb,
                    expires_at: row.expires_at,
                })
            })
            .collect();
        rows.sort_by_key(|row| {
            let (tag, team) = match row.how {
                How::Team(team) => (None, Some(team)),
                How::Tag { tag, team } => (Some(tag), team),
                _ => (None, None),
            };
            (std::cmp::Reverse(row.at), tag.is_some(), team, tag)
        });
        let foreign = path
            .iter()
            .position(|node| node.kind == Kind::ForeignCatalog);
        Self {
            subject,
            path,
            rows,
            foreign,
        }
    }

    /// Whether a row of `verb` on `path[at]` reaches `path[on]` (rule 2, and rule 5's exceptions for `WRITE` in
    /// a foreign catalog and `RUN CODE`).
    fn reaches(&self, at: usize, on: usize, row_verb: Verb, how: How) -> bool {
        reaches(self.path, self.foreign, at, on, row_verb, how)
    }

    /// Whether `MANAGE` held on `path[on]` covers `verb` there (rule 5).
    fn covered(&self, on: usize, verb: Verb) -> bool {
        match verb {
            Verb::RunCode => false,
            Verb::Write => self.foreign.is_none_or(|foreign| on < foreign),
            _ => true,
        }
    }

    /// The link that gives `verb` on `path[on]`, by the module doc's fixed order; `None` when nothing does. What
    /// has no end comes first: a grant with an end is named only when nothing else gives the verb.
    fn source(&self, on: usize, verb: Verb) -> Option<Link> {
        self.source_among(on, verb, false).or_else(|| {
            self.rows
                .iter()
                .any(|row| row.expires_at.is_some())
                .then(|| self.source_among(on, verb, true))
                .flatten()
        })
    }

    /// [`Held::source`] over every way of holding, the rows with an end among them only when `ending`.
    fn source_among(&self, on: usize, verb: Verb, ending: bool) -> Option<Link> {
        let link = |at: usize, verb: Verb, how: How| Link {
            on,
            verb,
            at,
            how,
            expires_at: None,
        };
        let row_of = |wanted: Verb| {
            self.rows
                .iter()
                .find(|row| {
                    row.verb == wanted
                        && (ending || row.expires_at.is_none())
                        && self.reaches(row.at, on, wanted, row.how)
                })
                .map(|row| Link {
                    expires_at: row.expires_at,
                    ..link(row.at, wanted, row.how)
                })
        };
        let kind = self.path[on].kind;
        if self.subject.agent && never_an_agents(verb, kind) {
            return None;
        }
        // The verb's own rows, nearest first.
        if let Some(held) = row_of(verb) {
            return Some(held);
        }
        if verb == Verb::RunCode {
            return None;
        }
        // Roles and membership; the admin's `MANAGE` comes after the rows below.
        for (role, holder) in &self.subject.roles {
            if *role != Role::Admin && role.gives(verb, kind) {
                return Some(link(0, verb, role_how(self.subject, *role, *holder)));
            }
        }
        if verb == Verb::Use && kind == Kind::Workspace && self.subject.member {
            return Some(link(0, verb, How::Member));
        }
        // `MANAGE` that covers the verb.
        if self.covered(on, verb) {
            if let Some(held) = row_of(Verb::Manage) {
                return Some(held);
            }
            if !self.subject.agent
                && let Some(at) = (0..=on)
                    .rev()
                    .find(|at| self.path[*at].owner == Some(self.subject.id))
            {
                return Some(link(at, Verb::Manage, How::Owner));
            }
            if let Some((role, holder)) = self
                .subject
                .roles
                .iter()
                .find(|(role, _)| *role == Role::Admin)
            {
                return Some(link(
                    0,
                    Verb::Manage,
                    role_how(self.subject, *role, *holder),
                ));
            }
        }
        if self.subject.org_admin && matches!(verb, Verb::Use | Verb::Manage) {
            return Some(link(0, verb, How::OrganizationAdmin));
        }
        None
    }

    /// Whether the subject holds some verb on `path[on]` (rule 7's first half).
    fn any(&self, on: usize) -> bool {
        PROBE_VERBS
            .into_iter()
            .any(|verb| self.source(on, verb).is_some())
            || self.rows.iter().any(|row| {
                matches!(row.verb, Verb::Create(_)) && self.reaches(row.at, on, row.verb, row.how)
            })
    }
}

fn role_how(subject: &Subject, role: Role, holder: Uuid) -> How {
    if holder == subject.id {
        How::Role(role, None)
    } else {
        How::Role(role, Some(holder))
    }
}
