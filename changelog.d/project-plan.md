- Internal: `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan`
  (`krishiv_platform_projects::routes::PLAN`): checks the resolved resources of an uploaded bundle, compares them with
  what the target manages and what is there, checks the caller's rights for every change, and stores the plan for 24
  hours. The first plan makes the project and the target, each target with an audit record. Kinds of object come from
  `krishiv_platform_api::project_kind::ProjectKind`; none is served yet, so only a plan without resources is stored.
  Not mounted by `platformd serve` yet.
