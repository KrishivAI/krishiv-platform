---
description: "Proposals in the Krishiv Platform: an agent never changes anything itself; it files a proposal that a person approves, rejects or lets expire."
---

# Approvals

An agent does not change things. A tool of class `write`, `propose_change`, files a proposal, and a person decides
on it.

Only an agent principal can file one. An agent cannot sign in yet ([Agents](index.md)), so in this release no
client can file a proposal; the routes and commands below are what a person decides with.

## What can be proposed

A proposal of kind `api` is one call to a platform API operation that takes proposals. Today those are changing and
deleting a [context item](context.md) (`update_context_item`, `delete_context_item`). A change to a file (kind
`diff`) and other kinds are refused with `KRISHIV_PROPOSAL_KIND_NOT_AVAILABLE`.

The same proposal filed again within 10 minutes returns the one already open.

## Who approves

A person, never an agent: any person who holds the rights the change needs. For the context items that is `MANAGE`
on the workspace. A person who does not hold them does not see the proposal at all. Nobody is notified yet: the
people who may decide look for open proposals. *(design: the agent's owner is told at once, the others after an
hour.)*

Accepting applies the change at once, as the person who accepted it and bound by their rights. The answer is
`applied`, or `failed` with the error's class.

## States

```text
open ── approved ── applying ── applied
  │                         └── failed
  ├── rejected
  ├── withdrawn   (by the agent that filed it)
  └── expired     (after 24 hours)
```

Only an open proposal can be decided; a second decision, or a decision on an expired proposal, is refused with
`KRISHIV_PROPOSAL_NOT_APPROVABLE`.

## Deciding

Read the operation and its arguments, not only the summary: the agent wrote the summary, and the platform derived the
operation, the object and the right it needs.

The `krishiv` CLI will have these commands *(design)*:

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
| `POST /api/v1/w/{ws}/proposals/{p}:accept`, `:reject` | Decide. |
| `POST /api/v1/w/{ws}/proposals/{p}:withdraw` | The agent takes its proposal back. |

Filing and each later step is an audit record (`mcp_proposal.file`, `proposal.accept`, `proposal.apply` and so on),
and the tool call that filed it is a row of [`system.ai.agent_activity`](../reference/system/agent-activity.md) with its
`proposal_id`.
