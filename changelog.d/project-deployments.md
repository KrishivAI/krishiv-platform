- Internal: design of project deployments, the platform side of `krishiv plan`, `krishiv deploy` and
  `krishiv rollback` (the code follows).
- A grant of `CREATE PROJECT` on a workspace; the full access check now decides `CREATE <kind>` grants, and the
  operator role creates catalogs, computes and jobs only.
