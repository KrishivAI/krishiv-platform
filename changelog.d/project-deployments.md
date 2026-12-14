- Internal: design of project deployments, the platform side of `krishiv plan`, `krishiv deploy` and
  `krishiv rollback` (the code follows).
- Added: a grant of `CREATE PROJECT` on a workspace; the full access check now decides `CREATE <kind>` grants, and the
  operator role creates catalogs, computes and jobs only.
- Internal: `POST /api/v1/w/{ws}/projects:suffix`, the caller's own suffix for per-person targets (not served yet).
- Internal: the route that takes a project's bundle, `PUT /api/v1/w/{ws}/projects/{project}/bundles/{version}` (not
  served yet).
- Internal: the reads of project deployments: `GET /api/v1/w/{ws}/projects`, a target, its deployments and one
  deployment with its resources (not served yet).
- Internal: the download of a deployment's files, `GET .../deployments/{deployment}/bundle`, an audited read (not served
  yet).
