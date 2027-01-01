---
description: "Send a workspace's lineage to Marquez, DataHub or another tool that reads OpenLineage: the setting, what is sent, and what happens when the receiver does not answer."
---

# Lineage export

Krishiv records which tables, files and topics each run read and wrote. The lineage export sends that to a tool
outside Krishiv as [OpenLineage](https://openlineage.io) events, for example to Marquez, DataHub or another data
catalog that accepts OpenLineage over HTTP.

It is a setting of one workspace, and it is off until an admin switches it on. There is no page for it in the console
yet: use the HTTP API.

## Before you switch it on

What is sent leaves Krishiv, and the receiver's own rules decide who can read it there. Each event holds:

- the names of the tables, views and topics that the run read and wrote, and their storage addresses, such as
  `s3://bucket/path`;
- the name of the job or pipeline, and when the run started and ended.

These are sent only if you choose so:

- `include_sql`: the SQL text of queries. The text can hold values from your data, such as a customer's name in a
  `WHERE`.
- `include_personal`: the tables in people's own schemas.

No rows of your tables are sent, and no user names.

## Switch it on

Each request needs `manage` on the workspace. See the [API reference](../reference/api/index.md) for authentication,
errors and `If-Match`.

| Request | What it does |
|---|---|
| `GET /api/v1/w/{ws}/settings/lineage-export` | Reads the setting and how the sending goes. |
| `PUT /api/v1/w/{ws}/settings/lineage-export` | Replaces the whole setting. |
| `POST /api/v1/w/{ws}/settings/lineage-export:test` | Sends one event to the stored address and answers what came of it. |

`PUT` needs `If-Match` with the version of the last `GET`, which is also in its `ETag`. The version is 0 before the
first change.

```json
{
  "enabled": true,
  "url": "https://marquez.example.com/api/v1/lineage",
  "header": {"name": "Authorization", "value": "Bearer …"},
  "namespace": "krishiv://sales",
  "include_sql": false,
  "include_personal": false
}
```

- `url` is the full address that takes the events, at most 2048 characters, without a user name or password in it. It
  uses `https`. `http` works only for a host that the server's outbound network policy names
  ([`KRISHIV_EGRESS_PRIVATE_HOSTS`](../reference/settings.md)). The server refuses an address that the policy does not
  allow.
- `header` is one header to send with each event, such as the receiver's API key. Leave it out if the receiver needs
  none. It works with an `https` address only. The value is stored encrypted, which needs the server's
  [root key](../reference/install.md#the-root-key), and no answer shows it again. To keep the stored value in a later
  `PUT`, send the header's `name` without `value`. A new host or a new header name needs the value again.
- `namespace` is the OpenLineage namespace of your jobs, 1 to 256 characters. When you leave it out the first time, it
  is `krishiv://` and the workspace's name. Choose it before you start: a receiver treats jobs in a new namespace as
  new jobs.

Sending starts with the runs that finish after you switch it on. Earlier runs are not sent, and neither are those that
finish while it is off.

The test sends the end of a run named `krishiv.connection_test` that read and wrote nothing. Marquez then lists that
job in your namespace.

## What a run looks like

Each finished run is sent as two events, `START` and `COMPLETE`, with the same `runId`. Both are sent after the run
has finished, each with its own time.

| In OpenLineage | In Krishiv |
|---|---|
| Job name | `<job>.<task>` for a task of a job, `<pipeline>.<table>` for a pipeline, `adhoc.person`, `adhoc.service` or `adhoc.agent` for other queries |
| Parent run | The job's run, for a task of a job |
| Dataset of a table | The bucket and the path of its files, with the table's name in the Iceberg catalog as a `symlinks` facet |
| Dataset of a view, or of a table without a bucket | `<workspace>/<catalog>/<schema>.<view>` in the address of the Iceberg catalog |
| Dataset of a file or a volume's folder | The bucket and the path |
| Dataset of a Kafka topic | The topic, in `kafka://<first bootstrap server>` |
| Dataset of a PostgreSQL table | `<database>.<schema>.<table>`, in `postgres://<host>:<port>` |

These are not sent:

- runs that failed or were cancelled, and runs that wrote nothing: Krishiv records lineage only for what was written;
- what a run read from or wrote to a branch of a table, as it would look like the table itself;
- the columns of a table, and which column was made from which;
- the SQL of pipelines;
- the SQL text of a query when a table, file or topic of it was left out, as the text would name it.

## When the receiver does not answer

A slow or broken receiver never holds up a run: the sending is separate, and each workspace has its own.

Any `2xx` answer means that the receiver took the event. Otherwise:

- After `400`, `413` or `422` the receiver does not want this event. The run is counted in `failed_runs`, and the next
  one is sent.
- After any other answer, or none, the server waits and sends the same run again. The pauses grow from 10 seconds to
  1 hour, and the server does not stop trying. The runs after it wait.
- When the receiver has been failing for a day, runs that have waited for more than a day are given up and counted in
  `failed_runs`.

A run can arrive twice, with the same `runId`, so that the receiver can keep one run.

`GET` answers how it goes in `status`:

| Field | Meaning |
|---|---|
| `last_success_at` | When the receiver last took a run. |
| `last_error`, `last_error_at` | The last problem, and when it was. |
| `failing_since`, `next_try_at` | Since when the receiver fails, and when the next attempt is. Both are `null` while it answers. |
| `failed_runs` | The runs that the receiver refused or that were given up. |
| `waiting`, `waiting_since` | The lineage records that wait, counted up to 10,000, and since when the oldest does. |

| `last_error` | What to check |
|---|---|
| `status_401`, `status_403` | The header's name and value. |
| `status_404` | The path in `url`. Marquez takes events at `/api/v1/lineage`. |
| `status_<code>` | The receiver's log. |
| `host_not_found`, `no_connection`, `no_answer_in_time` | The address, and whether the server can reach it. |
| `address_refused` | The server's outbound network policy. |
| `tls_failed` | The receiver's certificate: it must come from a public authority. |
| `bad_address` | The `url`. `http` works only while the policy names the host. |
| `bad_answer` | Whether the address is an HTTP server. |
| `header_not_opened` | The server's root key. Or send the header's value again. |

Any change of the setting ends the pause, and the server tries again at once.
