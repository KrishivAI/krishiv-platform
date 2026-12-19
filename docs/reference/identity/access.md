---
description: "The Krishiv Platform's access model: verbs, grants, workspace and organization roles, what you can see, and how to find out why you cannot do something."
---

# Access model

> **Draft.** The decision that checks grants is merged, and the catalog and statement routes use it. The grant and
> role routes below are not served yet. This page becomes final with them.

## Verbs and grants

A grant gives a principal one verb on one object. Objects form a tree: the workspace, and its catalogs,
computes, jobs and the rest below it. A grant flows down the tree to everything under its object. There are
no deny rules.

| Verb | Meaning | On data (SQL) | On resources |
|---|---|---|---|
| `USE` | See and enter | catalog, schema | workspace, compute, connection |
| `READ` | Read | table, view, volume (`SELECT`, `READ FILES`) | job and pipeline definitions and runs; a secret (use it, never see the value) |
| `WRITE` | Change content | table, volume (`MODIFY`, `WRITE FILES`) | job, pipeline (edit) |
| `RUN` | Execute | function (`EXECUTE`) | job, pipeline, compute (run queries on it), app |
| `CREATE <kind>` | Create children | catalog, schema | workspace: `CREATE CATALOG`, `CREATE COMPUTE`, `CREATE JOB`, `CREATE CONNECTION`, `CREATE APP`, `CREATE PROJECT` |
| `MANAGE` | Grant, configure, delete | every object | every object |
| `RUN CODE` | Use the code sandbox (agents only) | none | the workspace only |

`MANAGE` covers every other verb with two exceptions: it does not give `WRITE` in a foreign catalog, and it does
not give `RUN CODE`.

| Routes | What they do |
|---|---|
| `GET`, `POST`, `DELETE /api/v1/w/{ws}/grants` | A workspace's grants. |
| `GET`, `POST`, `DELETE /api/v1/org/grants` | Grants at the organization level. |
| `GET /api/v1/w/{ws}/shared` | What is shared with you. |

When you grant something that gives nothing, the answer warns you. `parent_not_visible` means that the grantee
lacks `USE` on a parent. `already_inherited` means that the grantee already has the verb from higher up.
In SQL on a compute, `GRANT` and `REVOKE` are refused in 0.1 ([what a statement may do](#what-a-statement-may-do)).

## Roles

A role is a named set of grants.

| Role | Where | What it is |
|---|---|---|
| `viewer`, `operator`, `admin` | One workspace | Set at `/api/v1/w/{ws}/role-bindings/{principal}`. The admin of a workspace does not need to be an organization admin. |
| `org_admin` | The organization | Set at `/api/v1/org/role-bindings/{principal}`. Manages people, teams and workspaces. It gives no right to data. |

## What you can see

If you cannot see an object, it does not exist for you. You see an object when you hold a verb on it and
`USE` on every object above it. Otherwise the API answers `404`, as it does for an object that does not
exist. A grant on a child does not make its parent visible.

## What you can do in a workspace

`GET /api/v1/w/{ws}/me/capabilities` answers what you may do in a workspace. The console builds its menu from it.

```json
{
  "verbs": { "compute": ["CREATE"] },
  "pages": ["home", "catalog", "sql", "computes", "queries", "usage"],
  "closed": [
    { "page": "access", "reason": "role" },
    { "page": "jobs", "reason": "phase" }
  ]
}
```

- `verbs` names the kinds of object that can be created directly in the workspace, each with `CREATE` when you may create
  one and an empty list when you may not. A kind that this release cannot create is not listed.
- `pages` names the console pages that are open to you.
- `closed` names every other page with a reason: `role` (your roles, or the scope of your token, do not cover it) or
  `phase` (this release does not have it yet). Later releases may add reasons.

Each call makes the decision again, with the same rule as the routes themselves. A page is open, and a kind has
`CREATE`, only when the route behind it would admit you. An open page can still show less to you than to an admin: for example, `queries` shows
your own queries and those on computes that you manage.

An organization admin who is not a member of the workspace gets the pages that manage it (`access`, `settings`). Anyone
else who is not a member gets `404`. A token that is limited to other workspaces gets `403`.

## What a statement may do

In 0.1 a statement on a compute (from the console or `/statements`) only reads, and it reads tables by name.

- Reading a file path (`` SELECT * FROM parquet.`/…` ``), writing, creating or dropping objects, `GRANT`, `REVOKE`, `SET` and temporary
  views are refused with the class `KRISHIV_STATEMENT_READ_ONLY`. Each statement runs in a session of its own, so a
  setting or a temporary view would not last to the next statement.
- Leave out the request's `catalog` and `schema`: engine 0.3.2 refuses a statement that has one, also with
  `KRISHIV_STATEMENT_READ_ONLY`. Name each table in full (`catalog.schema.table`).
- The compute's `system.queries` and `system.sessions` show you your own statements only.
- The compute's engine must support read-only sessions. On one that does not, every statement is refused with
  `KRISHIV_COMPUTE_ENGINE_NOT_READ_ONLY`, before its text is sent. Whoever runs the installation upgrades the engine.

## "Why can't I?"

`POST /api/v1/w/{ws}/access:explain` with `verb`, `object` and, optionally, `principal` answers `allowed` and the
chain of grants: for each link, the object, the verb, who holds it and what it came through. When access is
denied, the answer names the missing link, for example the `USE` on a parent.

Asking about yourself needs only `USE` on the workspace and is not recorded. Asking about someone else needs
`MANAGE` and is recorded in the audit log.
