---
description: "Follow one request from its support id to the platform's log and to the query the engine ran for it."
---

# Monitoring

## Traces

Every request to `platformd` starts a trace of its own. The trace's id is the request's support id, which each answer
carries in its `X-Request-Id` header and which the console shows with an error. One id therefore finds:

| Where | Field | What it says |
|---|---|---|
| The log of `platformd` (JSON lines) | `trace_id` | Why a request was refused or failed, with its route and status |
| `system.queries` on the compute | `trace_id` | The query that the request started |
| `system.ai.agent_activity` | `support_id` | The tool call of an agent |

To find the query of a request, run this on the compute that ran it:

```sql
SELECT * FROM system.queries WHERE trace_id = '<X-Request-Id of the request>'
```

You see your own statements only, as everywhere in `system.queries`.

- **It works for every way in**: the SQL editor, the statement API and an agent's tool all send the trace of the
  request that submitted the statement. Later requests for the same statement, such as reading its state or its result,
  have ids of their own.
- **Work that no request started** has no trace of a request.
- **Your own ids are kept, not continued.** When a client sends `traceparent` or `X-Request-Id`, `platformd` writes
  them to its log as `client_trace_id`, `client_span_id` and `client_request_id`, and starts its own trace beside them.
  An id that is not well formed is dropped.

`platformd` does not send traces to a collector.
