// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of project deployments, under `/api/v1/w/{ws}/projects`.
//!
//! A project is no object of the access model: its targets have owners and the right to make one is a grant on the
//! workspace. So each entry asks the gate only for `use` on the workspace, and the handler decides the rest. Whoever
//! may not do a thing gets the `404` of a project that does not exist.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, RawQuery, Request};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::project_kind::ProjectKind;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, CallerToken, Credential, HttpError, Method,
    MountError, RouteEntry, not_a_workspace_id, store_error,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageToken, PlatformId, ProjectDeploymentId,
    ProjectPlanId, SupportId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::bundles::{self, BUNDLE_BYTES, Bundle, NotStored};
use crate::by::By;
use crate::compare::compare;
use crate::deploy;
use crate::download::{self, Files};
use crate::drift::{self, ProjectDrift};
use crate::plan::{self, BUNDLE_GONE, Kinds, PLAN_BYTES, PlanRequest, ProjectPlan};
use crate::planned::{self, Maker, NewPlan};
use crate::reads::{
    self, Found, Paging, ProjectDeployment, ProjectDeploymentDetail, ProjectTarget,
    ProjectTargetItem, Sees,
};
use crate::room::{Full, Hash, Limits};
use crate::suffix;

/// `PUT /api/v1/w/{ws}/projects/{project}/bundles/{version}`. An upload leaves no audit record: it changes nothing
/// that anyone else can see, and the deployment that uses it has one.
pub static PUT_BUNDLE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/projects/{project}/bundles/{version}",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.body_limit(BUNDLE_BYTES)
.bytes_body(download::TAR)
.doc(Doc {
    operation_id: "put_project_bundle",
    summary: "Uploads the files of a project for a plan: a tar of at most 1 MiB, under its version: \
              `sha256:` and the SHA-256 of its bytes.",
    request: None,
    answers: &[Answer::empty(204, "The bundle is stored.")],
});

/// `POST /api/v1/w/{ws}/projects:suffix`. The first call makes the suffix, every later one answers the same. It leaves
/// no audit record: it gives no right, and nobody else's answer changes.
pub static MAKE_SUFFIX: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/projects:suffix",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "make_project_suffix",
    summary: "The caller's own suffix, which the names of their objects end in on a target with a row for each \
              person. The first call makes it; it never changes.",
    request: None,
    answers: &[Answer::json(200, "The suffix.", schema::<SuffixBody>)],
});

/// The answer of [`MAKE_SUFFIX`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SuffixBody {
    /// The suffix: a lower case letter, then at most 15 of `a-z` and `0-9`.
    pub suffix: String,
}

/// `GET /api/v1/w/{ws}/projects`.
pub static LIST_PROJECTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["project", "target", "id"])
.doc(Doc {
    operation_id: "list_project_targets",
    summary: "The projects and targets the caller may use, one item for each target; for an admin all of them.",
    request: None,
    answers: &[Answer::json(
        200,
        "The targets.",
        page_of::<ProjectTargetItem>,
    )],
});

/// The parameter of every route of a target that may have a row for each person.
const PERSON: &[QueryParam] = &[QueryParam::optional(
    "person",
    "On a target with a row for each person: whose row (`usr_...` or `sp_...`). Absent, the caller's own. Only an \
     admin of the workspace may name another.",
)];

/// `GET /api/v1/w/{ws}/projects/{project}/targets/{target}`.
pub static GET_TARGET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "get_project_target",
    summary: "One target with its current deployment; for an admin also who has a row of it.",
    request: None,
    answers: &[Answer::json(200, "The target.", schema::<ProjectTarget>)],
});

/// `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/drift`.
pub static GET_DRIFT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/drift",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "get_project_drift",
    summary: "What differs in the workspace from what was last deployed to the target: fields edited and objects \
              deleted outside the project.",
    request: None,
    answers: &[Answer::json(
        200,
        "The differences, by address.",
        schema::<ProjectDrift>,
    )],
});

/// `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments`.
pub static LIST_DEPLOYMENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at", "id"])
.query(PERSON)
.doc(Doc {
    operation_id: "list_project_deployments",
    summary: "The deployments of a target without their resources, newest first.",
    request: None,
    answers: &[Answer::json(
        200,
        "The deployments.",
        page_of::<ProjectDeployment>,
    )],
});

/// `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}`.
pub static GET_DEPLOYMENT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "get_project_deployment",
    summary: "One deployment of a target, with how far each of its resources is.",
    request: None,
    answers: &[Answer::json(
        200,
        "The deployment.",
        schema::<ProjectDeploymentDetail>,
    )],
});

/// `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle`.
pub static GET_BUNDLE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::AuditedRead(download::DOWNLOAD),
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "get_project_deployment_bundle",
    summary: "The files of a deployment, as the tar that was uploaded. `410` once they were removed to make room.",
    request: None,
    answers: &[Answer::bytes(200, "The files.", download::TAR)],
});

/// `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan`. A plan leaves an audit record only when
/// it makes a target or a per-person target name; the plan itself changes nothing anyone else sees.
pub static PLAN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::Action(planned::TARGET_CREATE),
)
.phase(2)
.body_limit(PLAN_BYTES)
.doc(Doc {
    operation_id: "plan_project_deployment",
    summary: "Compares the resolved resources of an uploaded bundle with what the target manages and what is there, \
              checks every resource and the caller's rights, and stores the plan for a deployment. The first plan \
              makes the project and the target. A plan with any problem is not stored: `400` lists them all.",
    request: Some(schema::<PlanRequest>),
    answers: &[Answer::json(200, "The plan.", schema::<ProjectPlan>)],
});

/// `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments`. It takes an `Idempotency-Key`: the same key
/// again answers the first `202` and the same deployment.
pub static DEPLOY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::Action(deploy::ACCEPT),
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "create_project_deployment",
    summary: "Deploys a stored plan of the caller's: checks the rights again, and that neither the target nor an \
              object it changes moved since the plan, then starts the deployment. `409` names what moved.",
    request: Some(schema::<DeployRequest>),
    answers: &[Answer::json(
        202,
        "The deployment, applying (or done at once when the plan changes nothing).",
        schema::<ProjectDeploymentDetail>,
    )],
});

/// `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}:cancel`. The owner, the person of
/// a per-person row, or an admin of the workspace with `?person=`: those who see the target.
pub static CANCEL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}:cancel",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::Action(deploy::CANCEL),
)
.phase(2)
.query(PERSON)
.doc(Doc {
    operation_id: "cancel_project_deployment",
    summary: "Cancels a deployment that is applying: the resource in progress finishes, the others are not run, and \
              it ends `cancelled`. What was applied stays. Asking again changes nothing; `409` once it has ended.",
    request: None,
    answers: &[Answer::json(
        202,
        "The deployment, still applying until the loop takes the cancel.",
        schema::<ProjectDeploymentDetail>,
    )],
});

/// The body of [`DEPLOY`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeployRequest {
    /// The plan to deploy (`ppl_...`), as `deployments:plan` answered it.
    pub plan: String,
}

/// The entries of this module.
#[must_use]
pub fn project_entries() -> Vec<&'static RouteEntry> {
    vec![
        &PUT_BUNDLE,
        &MAKE_SUFFIX,
        &LIST_PROJECTS,
        &GET_TARGET,
        &GET_DRIFT,
        &LIST_DEPLOYMENTS,
        &GET_DEPLOYMENT,
        &GET_BUNDLE,
        &PLAN,
        &DEPLOY,
        &CANCEL,
    ]
}

/// The project routes: the store, the limits, and the question whether the caller may make a project.
#[derive(Clone)]
pub struct Projects {
    store: Store,
    holds: Arc<dyn HoldsCheck>,
    limits: Limits,
    kinds: Kinds,
}

impl std::fmt::Debug for Projects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Projects").finish_non_exhaustive()
    }
}

impl Projects {
    /// Over `store`, within `limits`; `holds` is asked whether the caller holds `CREATE PROJECT` on the workspace.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>, limits: Limits) -> Self {
        Self {
            store,
            holds,
            limits,
            kinds: Kinds::new(),
        }
    }

    /// With the kinds of object that a project may manage. Without one, a plan that declares a resource is refused.
    #[must_use]
    pub fn with_kinds(mut self, kinds: impl IntoIterator<Item = Arc<dyn ProjectKind>>) -> Self {
        self.kinds = kinds.into_iter().map(|kind| (kind.kind(), kind)).collect();
        self
    }

    /// Refuses with `404` whoever may not upload to `project`: those who may are a holder of `CREATE PROJECT`, the
    /// owner of a target in it, and every member if it has a target for each person.
    async fn may_upload(&self, caller: &Caller, ws: &str, project: &str) -> Result<(), ApiError> {
        let params = [("ws".to_owned(), ws.to_owned())];
        if self
            .holds
            .holds(caller, "create", "project", &params)
            .await?
        {
            return Ok(());
        }
        if !is_name(project) {
            return Err(ApiError::not_found());
        }
        let mut tx = self.workspace(caller, ws).await?;
        let may: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
               SELECT 1 FROM projects p \
               JOIN project_target_names n \
                 ON (n.org_id, n.workspace_id, n.project_id) = (p.org_id, p.workspace_id, p.id) \
               LEFT JOIN project_targets t \
                 ON (t.org_id, t.workspace_id, t.target_name_id) = (n.org_id, n.workspace_id, n.id) \
               WHERE p.name = $1 AND (n.per_person OR t.owner_id = $2))",
        )
        .bind(project)
        .bind(caller.principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| store_error(e.into()))?;
        tx.rollback().await.map_err(store_error)?;
        may.then_some(()).ok_or_else(ApiError::not_found)
    }

    async fn workspace(&self, caller: &Caller, ws: &str) -> Result<TenantTx, ApiError> {
        let id = workspace_of(ws)?;
        self.store
            .workspace(caller.org_id, id.as_uuid())
            .await
            .map_err(store_error)
    }

    async fn put_bundle(
        &self,
        by: By,
        (ws, project, version): (&str, &str, &str),
        request: Request,
    ) -> Result<(), ApiError> {
        let caller = &by.caller;
        let workspace = workspace_of(ws)?.as_uuid();
        self.may_upload(caller, ws, project).await?;
        if !is_name(project) {
            return Err(invalid(
                "The project's name is not valid.",
                "project",
                "starts with a lower case letter and has at most 63 of `a-z`, `0-9` and `-`",
            ));
        }
        let named = version_of(version).ok_or_else(|| {
            invalid(
                "The bundle's version is not valid.",
                "version",
                "is `sha256:` and the bundle's SHA-256 in 64 lower case hexadecimal digits",
            )
        })?;
        let tar = Bytes::from_request(request, &()).await.map_err(|e| {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::payload_too_large().with_hint("A bundle has at most 1 MiB.")
            } else {
                ApiError::new(ErrorCode::InvalidRequest, "The body could not be read.")
            }
        })?;
        if tar.is_empty() {
            return Err(
                ApiError::new(ErrorCode::InvalidRequest, "The bundle is empty.")
                    .with_hint("Send the tar of the project's files as the body."),
            );
        }
        let hash = bundles::hash(&tar);
        if hash != named {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "The bundle's SHA-256 is not the version in the path.",
            )
            .with_hint(
                "Upload it again: it was changed on the way, or the version is of other files.",
            ));
        }
        let mut tx = self.workspace(caller, ws).await?;
        let bundle = Bundle {
            org: caller.org_id,
            workspace,
            project,
            uploader: caller.principal_id,
            tar: &tar,
            hash,
        };
        let removed = bundles::store(&mut tx, bundle, self.limits)
            .await
            .map_err(|e| match e {
                NotStored::Full(full) => self.full(full),
                NotStored::Store(e) => store_error(e),
            })?;
        deploy::lost(&mut tx, &removed.lost, "upload", Some(by)).await?;
        tx.commit().await.map_err(store_error)
    }

    async fn make_suffix(&self, caller: &Caller, ws: &str) -> Result<SuffixBody, ApiError> {
        let workspace = workspace_of(ws)?.as_uuid();
        let mut tx = self.workspace(caller, ws).await?;
        let suffix = suffix::suffix(&mut tx, caller.org_id, workspace, caller.principal_id)
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        suffix.map(|suffix| SuffixBody { suffix }).ok_or_else(|| {
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Only a person or a service principal can have a target of its own.",
            )
        })
    }

    /// Whether the caller administers the workspace, and whether they may make projects in it.
    async fn sees(&self, caller: &Caller, ws: &str) -> Result<Sees, ApiError> {
        let params = [("ws".to_owned(), ws.to_owned())];
        let admin = self
            .holds
            .holds(caller, "manage", "workspace", &params)
            .await?;
        let maker = self
            .holds
            .holds(caller, "create", "project", &params)
            .await?;
        Ok(Sees {
            caller: caller.principal_id,
            admin,
            maker,
        })
    }

    async fn list(
        &self,
        caller: &Caller,
        ws: &str,
        paging: &Paging,
    ) -> Result<Page<ProjectTargetItem>, ApiError> {
        let sees = self.sees(caller, ws).await?;
        let mut tx = self.workspace(caller, ws).await?;
        let page = reads::projects(&mut tx, sees, paging).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(page)
    }

    /// The target that `at` and `person` name, if the caller may see it, and the transaction it was read in.
    async fn find(
        &self,
        caller: &Caller,
        at: &TargetPath,
        person: Option<&str>,
    ) -> Result<(TenantTx, Sees, Found), ApiError> {
        let person = person.map(reads::person_of).transpose()?;
        let sees = self.sees(caller, &at.ws).await?;
        let mut tx = self.workspace(caller, &at.ws).await?;
        let found = reads::find(&mut tx, sees, (&at.project, &at.target), person).await?;
        Ok((tx, sees, found))
    }

    async fn target(
        &self,
        caller: &Caller,
        at: &TargetPath,
        person: Option<&str>,
    ) -> Result<ProjectTarget, ApiError> {
        let (mut tx, sees, found) = self.find(caller, at, person).await?;
        let target = reads::target(&mut tx, sees, (&at.project, &at.target), found).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(target)
    }

    async fn drift(
        &self,
        caller: &Caller,
        at: &TargetPath,
        person: Option<&str>,
    ) -> Result<ProjectDrift, ApiError> {
        let person = person.map(reads::person_of).transpose()?;
        let sees = self.sees(caller, &at.ws).await?;
        // One state for the target, its deployment, what was applied and the objects: a step of a deployment that
        // commits between two of these reads would show as a change made by hand.
        let ws = workspace_of(&at.ws)?.as_uuid();
        let mut tx = self
            .store
            .workspace_snapshot(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = reads::find(&mut tx, sees, (&at.project, &at.target), person).await?;
        let drift = drift::read(&mut tx, &self.kinds, &found).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(drift)
    }

    async fn deployments(
        &self,
        caller: &Caller,
        at: &TargetPath,
        person: Option<&str>,
        paging: &Paging,
    ) -> Result<Page<ProjectDeployment>, ApiError> {
        let (mut tx, _, found) = self.find(caller, at, person).await?;
        let page = reads::deployments(&mut tx, &found, paging).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(page)
    }

    async fn deployment(
        &self,
        caller: &Caller,
        at: &TargetPath,
        id: &str,
        person: Option<&str>,
    ) -> Result<ProjectDeploymentDetail, ApiError> {
        let (mut tx, _, found) = self.find(caller, at, person).await?;
        let detail = reads::one_deployment(&mut tx, &found, id).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(detail)
    }

    /// A deployment's files. Their record is committed before the first byte goes out, so a download that breaks off
    /// has one too.
    async fn bundle(
        &self,
        by: By,
        at: &TargetPath,
        id: &str,
        person: Option<&str>,
    ) -> Result<Files, ApiError> {
        let (mut tx, _, found) = self.find(&by.caller, at, person).await?;
        let files = download::files(&mut tx, &found, id).await?;
        download::record(&mut tx, by, (&at.project, &at.target), &found, &files).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(files)
    }

    /// A plan of `at` for the caller: see [`crate::plan`] and [`crate::planned`].
    async fn plan(
        &self,
        by: By,
        at: &TargetPath,
        request: PlanRequest,
    ) -> Result<ProjectPlan, ApiError> {
        let caller = &by.caller;
        let workspace = workspace_of(&at.ws)?.as_uuid();
        if !(is_name(&at.project) && is_name(&at.target)) {
            return Err(ApiError::not_found());
        }
        let sees = self.sees(caller, &at.ws).await?;
        let mut tx = self.workspace(caller, &at.ws).await?;
        let suffix: Option<String> =
            sqlx::query_scalar("SELECT suffix FROM project_suffixes WHERE person_id = $1")
                .bind(caller.principal_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| store_error(e.into()))?;
        let maker = Maker {
            sees,
            by,
            org: caller.org_id,
            workspace,
            project: &at.project,
            target: &at.target,
        };
        let wanted = match plan::read(request, caller.principal_id, suffix.as_deref(), &self.kinds)
        {
            Ok(wanted) => wanted,
            Err(refused) => return Err(self.all_problems(&mut tx, maker, refused).await),
        };
        if !planned::uploaded(&mut tx, &at.project, caller.principal_id, &wanted.bundle).await? {
            return Err(
                ApiError::gone("You have no upload of this bundle to this project.")
                    .with_class(BUNDLE_GONE, None)
                    .with_hint("Upload it again, then ask for the plan again."),
            );
        }
        let target = planned::target(&mut tx, maker, wanted.per_person).await?;
        let held = planned::held(&mut tx, &self.kinds, target.id).await?;
        let occupied = planned::occupied(&mut tx, &self.kinds, &wanted.declared, &held).await?;
        let compared = compare(&wanted.declared, &held, &occupied, false);
        if !compared.occupied.is_empty() {
            return Err(problems_answer(occupied_problems(&compared.occupied)));
        }
        self.may_change(caller, &at.ws, &compared).await?;
        let base = planned::base(&mut tx, target.current).await?;
        let resolved = bundles::hash(&wanted.resolved);
        let unchanged = base.as_ref().is_some_and(|base| {
            base.done
                && base.bundle == wanted.bundle
                && base.resolved == resolved
                && base.run_as == wanted.run_as
                && base.by == caller.principal_id
                && compared.unchanged()
        });
        let id = Uuid::now_v7();
        let new = NewPlan {
            id,
            target: &target,
            maker: caller.principal_id,
            bundle: wanted.bundle,
            resolved: &wanted.resolved,
            run_as: wanted.run_as,
            changes: plan::stored_changes(&compared),
            drift: serde_json::to_value(&compared.drift)
                .map_err(|_| store_error(plan::odd("a drift list that is not JSON")))?,
        };
        let expires_at = planned::store(&mut tx, (caller.org_id, workspace), new, self.limits, by)
            .await
            .map_err(|e| match e {
                planned::NotStored::Full(full) => self.full(full),
                planned::NotStored::Refused(e) => e,
            })?;
        tx.commit().await.map_err(store_error)?;
        let (changes, drift) = plan::answer_lists(&compared);
        Ok(ProjectPlan {
            id: ProjectPlanId::from_uuid(id).to_string(),
            target: at.target.clone(),
            base: base.as_ref().map(|b| reads::version_text(&b.bundle)),
            base_deployment: base.map(|b| ProjectDeploymentId::from_uuid(b.id).to_string()),
            version: reads::version_text(&wanted.bundle),
            rollback_to: None,
            changes,
            drift,
            identities: Vec::new(),
            kept: compared.kept,
            unchanged,
            expires_at,
        })
    }

    /// Deploys the plan of `request` on `at`: see [`crate::deploy`]. The answer is stored under the request's
    /// `Idempotency-Key` in the same transaction.
    async fn deploy(
        &self,
        by: By,
        at: &TargetPath,
        person: Option<&str>,
        request: DeployRequest,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        let workspace = workspace_of(&at.ws)?.as_uuid();
        let plan = request
            .plan
            .parse::<ProjectPlanId>()
            .map_err(|_| invalid("The plan is not valid.", "plan", "is not the id of a plan"))?
            .as_uuid();
        let (mut tx, _, found) = self.find(caller, at, person).await?;
        let Some(target) = found.row else {
            return Err(deploy::plan_gone());
        };
        let accept = deploy::Accept {
            org: caller.org_id,
            workspace,
            ws: &at.ws,
            target,
            plan,
        };
        let id = deploy::accept(
            &mut tx,
            (&self.kinds, &*self.holds),
            by,
            accept,
            self.limits,
        )
        .await
        .map_err(|e| match e {
            planned::NotStored::Full(full) => self.full(full),
            planned::NotStored::Refused(e) => e,
        })?;
        let id = ProjectDeploymentId::from_uuid(id).to_string();
        let detail = reads::one_deployment(&mut tx, &found, &id).await?;
        let body = serde_json::to_value(&detail)
            .map_err(|_| store_error(plan::odd("a deployment that is not JSON")))?;
        let mut location = format!(
            "/api/v1/w/{}/projects/{}/targets/{}/deployments/{id}",
            at.ws, at.project, at.target
        );
        if let Some(person) = person {
            location.push_str("?person=");
            location.push_str(person);
        }
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(location);
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// Asks to cancel a deployment; see [`CANCEL`].
    async fn cancel(
        &self,
        by: By,
        at: &TargetPath,
        id: &str,
        person: Option<&str>,
    ) -> Result<(StatusCode, ApiJson<ProjectDeploymentDetail>), ApiError> {
        let caller = &by.caller;
        let deployment = reads::deployment_id(id)?.as_uuid();
        let (mut tx, _, found) = self.find(caller, at, person).await?;
        let target = found.row.ok_or_else(ApiError::not_found)?;
        deploy::cancel(&mut tx, by, target, deployment).await?;
        let detail = reads::one_deployment(&mut tx, &found, id).await?;
        tx.commit().await.map_err(store_error)?;
        Ok((StatusCode::ACCEPTED, ApiJson(detail)))
    }

    /// The `400` of a request with problems, with the names among its checked resources that another object holds
    /// added, so that one answer lists every problem. Finding those needs the target; a refusal of that (`404`,
    /// `403`, `409`) gives the problems found so far, as before, and a store failure is answered as one.
    async fn all_problems(
        &self,
        tx: &mut TenantTx,
        maker: Maker<'_>,
        refused: plan::Refused,
    ) -> ApiError {
        let mut problems = refused.problems;
        if !refused.declared.is_empty() {
            let more = async {
                let target = planned::target(tx, maker, refused.per_person).await?;
                let held = planned::held(tx, &self.kinds, target.id).await?;
                let occupied = planned::occupied(tx, &self.kinds, &refused.declared, &held).await?;
                Ok::<_, ApiError>(compare(&refused.declared, &held, &occupied, false).occupied)
            };
            match more.await {
                Ok(occupied) => problems.extend(occupied_problems(&occupied)),
                Err(e) if e.status() >= 500 => return e,
                Err(_) => {}
            }
        }
        problems_answer(problems)
    }

    /// Refuses with `403` a plan with a change the caller has not every right for, and names each such change.
    async fn may_change(
        &self,
        caller: &Caller,
        ws: &str,
        compared: &crate::compare::Compared,
    ) -> Result<(), ApiError> {
        let missing =
            deploy::missing_rights(&*self.holds, caller, ws, &self.kinds, &compared.changes)
                .await?;
        if missing.is_empty() {
            return Ok(());
        }
        Err(ApiError::permission_denied(
            "You may not make every change of this plan; nothing was stored.",
            Value::Array(missing),
        ))
    }

    /// The refusal at a limit. It says whose limit it is, and nothing of what others store.
    fn full(&self, full: Full) -> ApiError {
        let (quota, limit, message, hint) = match full {
            Full::Principal => (
                "project_storage_principal",
                self.limits.principal,
                "Your uploads, plans and deployments use all the storage you may have in this workspace.",
                "Remove targets you no longer need, then try again.",
            ),
            Full::Workspace => (
                "project_storage_workspace",
                self.limits.workspace,
                "The workspace's storage for project deployments is full.",
                "Remove targets that nobody needs, or ask an admin of the workspace.",
            ),
        };
        let facts = Map::from_iter([
            ("quota".to_owned(), Value::from(quota)),
            ("limit_bytes".to_owned(), Value::from(limit)),
        ]);
        ApiError::new(ErrorCode::QuotaExceeded, message)
            .with_facts(facts)
            .with_hint(hint)
    }
}

/// The `400` of a plan with problems.
fn problems_answer(problems: Vec<FieldProblem>) -> ApiError {
    ApiError::invalid_fields("The plan has problems; nothing was stored.", problems)
}

/// The problems of declared names that another object holds. Whether the caller may see that object or not, the
/// answer says only that the name is not available.
fn occupied_problems(occupied: &[String]) -> Vec<FieldProblem> {
    occupied
        .iter()
        .map(|address| FieldProblem {
            field: format!("resources.{address}"),
            problem: "the name is not available; a project cannot take over an object yet"
                .to_owned(),
        })
        .collect()
}

/// The path of a target.
#[derive(Debug, Deserialize)]
struct TargetPath {
    ws: String,
    project: String,
    target: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetQuery {
    person: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeploymentsQuery {
    person: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller.map(|Extension(caller)| caller).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

fn workspace_of(text: &str) -> Result<WorkspaceId, ApiError> {
    text.parse()
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

fn invalid(message: &str, field: &str, problem: &str) -> ApiError {
    let problem = FieldProblem {
        field: field.to_owned(),
        problem: problem.to_owned(),
    };
    ApiError::invalid_fields(message, vec![problem])
}

/// Whether `text` can name a project or a target, as the tables check it.
pub(crate) fn is_name(text: &str) -> bool {
    text.len() <= 63
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The hash that `text` writes as `sha256:` and lower case hexadecimal digits: one spelling for each version, the
/// one [`reads::version_text`] writes.
pub(crate) fn version_of(text: &str) -> Option<Hash> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let (pairs, rest) = text.strip_prefix("sha256:")?.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let bytes: Option<Vec<u8>> = pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? * 16 + digit(*low)?))
        .collect();
    bytes?.try_into().ok()
}

/// Mounts the entries of [`project_entries`] on `router`, answered from `projects`. The router needs the access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_projects<S>(
    router: ApiRouter<S>,
    projects: &Projects,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let upload = projects.clone();
    let router = router.mount(
        &PUT_BUNDLE,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              support: Option<Extension<SupportId>>,
              Path((ws, project, version)): Path<(String, String, String)>,
              request: Request| async move {
            upload
                .put_bundle(
                    by_of(caller, token, support)?,
                    (&ws, &project, &version),
                    request,
                )
                .await
                .map(|()| StatusCode::NO_CONTENT)
                .map_err(HttpError)
        },
    )?;
    let router = mount_reads(router, projects)?;
    let router = mount_drift(router, projects)?;
    let planner = projects.clone();
    let router = router.mount(
        &PLAN,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              support: Option<Extension<SupportId>>,
              Path(at): Path<TargetPath>,
              ApiJson(request): ApiJson<PlanRequest>| async move {
            planner
                .plan(by_of(caller, token, support)?, &at, request)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let deployer = projects.clone();
    let router = router.mount(
        &DEPLOY,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              support: Option<Extension<SupportId>>,
              IdempotentRequest(reservation): IdempotentRequest,
              Path(at): Path<TargetPath>,
              ApiQuery(query): ApiQuery<TargetQuery>,
              ApiJson(request): ApiJson<DeployRequest>| async move {
            deployer
                .deploy(
                    by_of(caller, token, support)?,
                    &at,
                    query.person.as_deref(),
                    request,
                    reservation.as_ref(),
                )
                .await
                .map(IntoResponse::into_response)
                .map_err(HttpError)
        },
    )?;
    let canceller = projects.clone();
    let router = router.mount(
        &CANCEL,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              support: Option<Extension<SupportId>>,
              Path((ws, project, target, id)): Path<(String, String, String, String)>,
              ApiQuery(query): ApiQuery<TargetQuery>,
              body: Bytes| async move {
            let by = by_of(caller, token, support)?;
            no_fields(&body).map_err(HttpError)?;
            let at = TargetPath {
                ws,
                project,
                target,
            };
            canceller
                .cancel(by, &at, &id, query.person.as_deref())
                .await
                .map_err(HttpError)
        },
    )?;
    let projects = projects.clone();
    router.mount(
        &MAKE_SUFFIX,
        move |caller: Option<Extension<Caller>>, Path(ws): Path<String>, body: Bytes| async move {
            let caller = signed_in(caller)?;
            no_fields(&body).map_err(HttpError)?;
            projects
                .make_suffix(&caller, &ws)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

fn mount_drift<S>(router: ApiRouter<S>, projects: &Projects) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let drift = projects.clone();
    router.mount(
        &GET_DRIFT,
        move |caller: Option<Extension<Caller>>,
              Path(at): Path<TargetPath>,
              ApiQuery(query): ApiQuery<TargetQuery>| async move {
            drift
                .drift(&signed_in(caller)?, &at, query.person.as_deref())
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

/// Who sent the request, from what the frame put on it.
fn by_of(
    caller: Option<Extension<Caller>>,
    token: Option<Extension<CallerToken>>,
    support: Option<Extension<SupportId>>,
) -> Result<By, HttpError> {
    Ok(By {
        caller: signed_in(caller)?,
        token: token.map(|Extension(token)| token),
        support: support.map(|Extension(support)| support),
    })
}

fn mount_reads<S>(router: ApiRouter<S>, projects: &Projects) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let list = projects.clone();
    let router = router.mount(
        &LIST_PROJECTS,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<ListQuery>| async move {
            let caller = signed_in(caller)?;
            let paging = Paging::new(raw.as_deref(), query.page_size, query.page_token.as_ref())
                .map_err(HttpError)?;
            list.list(&caller, &ws, &paging)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let target = projects.clone();
    let router = router.mount(
        &GET_TARGET,
        move |caller: Option<Extension<Caller>>,
              Path(at): Path<TargetPath>,
              ApiQuery(query): ApiQuery<TargetQuery>| async move {
            target
                .target(&signed_in(caller)?, &at, query.person.as_deref())
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let deployments = projects.clone();
    let router = router.mount(
        &LIST_DEPLOYMENTS,
        move |caller: Option<Extension<Caller>>,
              Path(at): Path<TargetPath>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<DeploymentsQuery>| async move {
            let caller = signed_in(caller)?;
            let paging = Paging::new(raw.as_deref(), query.page_size, query.page_token.as_ref())
                .map_err(HttpError)?;
            deployments
                .deployments(&caller, &at, query.person.as_deref(), &paging)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let bundle = projects.clone();
    let router = router.mount(
        &GET_BUNDLE,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              support: Option<Extension<SupportId>>,
              Path((ws, project, target, id)): Path<(String, String, String, String)>,
              ApiQuery(query): ApiQuery<TargetQuery>| async move {
            let by = by_of(caller, token, support)?;
            let at = TargetPath {
                ws,
                project,
                target,
            };
            bundle
                .bundle(by, &at, &id, query.person.as_deref())
                .await
                .map_err(HttpError)
        },
    )?;
    let deployment = projects.clone();
    router.mount(
        &GET_DEPLOYMENT,
        move |caller: Option<Extension<Caller>>,
              Path((ws, project, target, id)): Path<(String, String, String, String)>,
              ApiQuery(query): ApiQuery<TargetQuery>| async move {
            let at = TargetPath {
                ws,
                project,
                target,
            };
            deployment
                .deployment(&signed_in(caller)?, &at, &id, query.person.as_deref())
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_has_one_spelling() {
        let hash = bundles::hash(b"tar");
        let text = reads::version_text(&hash);
        assert_eq!(version_of(&text), Some(hash));
        assert_eq!(version_of(&text[7..]), None);
        assert_eq!(version_of(&text.to_uppercase()), None);
        assert_eq!(version_of(&text[..69]), None);
        assert_eq!(version_of(&text[..70]), None);
        assert_eq!(version_of(&format!("{text}00")), None);
        assert_eq!(version_of(&format!("{}zz", &text[..69])), None);
    }

    #[test]
    fn names_are_those_the_tables_take() {
        for good in ["a", "sales-2", &"a".repeat(63)] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "-a", "2a", "Sales", "a_b", "a.b", "é", &"a".repeat(64)] {
            assert!(!is_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = signed_in(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }
}
