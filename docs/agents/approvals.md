---
description: "Proposals in the Krishiv Platform: an agent never changes anything itself; it files a proposal that a person approves, rejects or lets expire."
---

# Approvals

> **Draft.** Only part of this page is served. An agent can propose an update or a delete of a workspace context
> item, and a person decides in the console, see [Approvals](../console/approvals-and-flags.md#approvals), or through
> the routes below. Still *(design)*: `diff` proposals and the refusal of one whose file changed, telling the owner and
> other approvers, the expiry of an approved proposal, and the `krishiv approvals` commands.

An agent does not change things. A tool of class `write`, such as `propose_change`, files a proposal, and a person
decides on it.

## What can be proposed

| Kind | A proposal of this kind is |
|---|---|
| `api` | One call to a platform API route that accepts proposals. |
| `diff` | A change to one file of a volume, against the version the agent read. |

Proposals of other kinds come later; one filed now is refused with `KRISHIV_PROPOSAL_KIND_NOT_AVAILABLE`.

The same proposal filed again within 10 minutes returns the one already open.

## Who approves

A person, never an agent. For an agent principal, any person who holds the rights the change needs may approve.
The agent's owner is told at once; the other people who could approve are told after an hour if the owner has
not decided. A person who does not hold those rights does not see the proposal at all.

An approved change runs as the person who approved it, bound by their rights, and records the agent as the one
that asked.

## States

```text
open ── approved ── applying ── applied
  │                         └── failed
  ├── rejected
  ├── withdrawn   (by the agent that filed it)
  └── expired     (after 24 hours, the workspace's approval_expiry_seconds)
```

An approved proposal that nothing could start within an hour will also expire *(design)*. Today an approved change is
made at once.

Only an open proposal can be approved; a second approver gets `KRISHIV_PROPOSAL_NOT_APPROVABLE` with its current
state. The same goes for one that has expired. A `diff` whose file changed since the agent read it will be refused
*(design)*.

## Deciding

Read the operation and its arguments, not only the summary: the agent wrote the summary, and the platform derived the
operation, the object and the right it needs.

```sh
krishiv approvals list
krishiv approvals show <id>
krishiv approvals accept <id>
krishiv approvals reject <id>
```

| Routes | What they do |
|---|---|
| `GET /api/v1/w/{ws}/proposals` | The proposals you may see. |
| `GET /api/v1/w/{ws}/proposals/{p}` | One proposal with what it would do, in full. |
| `POST /api/v1/w/{ws}/proposals/{p}:accept`, `:reject` | Decide. `:accept` makes the change before it answers, and answers with the proposal: `applied`, or `failed` with the reason. |
| `POST /api/v1/w/{ws}/proposals/{p}:withdraw` | The agent takes its proposal back. |

Each step is an audit record: `mcp_proposal.file` when the agent files it, then `proposal.accept`, `proposal.apply`,
`proposal.reject`, `proposal.withdraw` or `proposal.expire`. The tool call that filed it is a row of
[`system.ai.agent_activity`](../reference/system/agent-activity.md) with its `proposal_id`.
