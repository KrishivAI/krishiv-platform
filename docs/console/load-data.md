---
description: "Connections to PostgreSQL databases outside the platform, and storage credentials and external locations for files in your own S3 buckets: what each holds and who can make, use and change one."
---

# Load data

## Connections

> **Draft.** The API lists, creates, changes and deletes connections, but a connection needs a secret with the
> password, and nothing yet lets you create a secret, in the console or through the API. Nothing connects to the
> database yet either: a connection cannot be tested, and a database cannot be registered in the catalog with it. Until
> then the console offers no new connection.

A connection says how Krishiv signs in to one PostgreSQL database outside the platform: where the server is, which
database, which user, and which secret holds the password. It belongs to a workspace. A connection is for reading; it
never writes to the database.

**Catalog** lists the connections that you may use under **Connections**. Open one to see its host and database. People
who manage it also see the user and the read limits.

### What you need

- **`CREATE CONNECTION`** on the workspace. Workspace admins can grant it.
- **A secret with the password**, with `READ` on it and `USE` on its catalog and schema. The connection holds the
  secret's name, `catalog.schema.secret`, and never the password.
- **A database user that can only read.** Krishiv does not need more.

### Options

| Option | Default | What it is |
|---|---|---|
| `host` | required | The server's name or IP address, without a scheme, user or port |
| `port` | 5432 | The server's port |
| `database` | required | One database, as PostgreSQL names it |
| `user` | required | The database user |
| `tls` | `verify-full` | How the server's certificate is checked: `verify-full` or `verify-ca`. A connection without TLS is not possible |
| `read.replica_host` | none | A replica to read from in place of `host` |
| `read.max_sessions` | 4 | The most sessions that the workspace opens at once, 1 to 64 |
| `read.statement_timeout_seconds` | 300 | After how many seconds the server ends a statement, at most 86,400 |
| `read.max_estimated_rows` | 10,000,000 | The most rows that a scan may be estimated to read |
| `read.parallel_min_rows` | 1,000,000 | From how many rows a table is read in parts at once |
| `read.parallel_on_primary` | `false` | Whether a table is read in parts from the primary too, and not only from a replica |
| `read.large_scan_hint` | `managers` | Who is told to import a table in place of reading it whole: `managers` or `everyone` |

The console asks for the name, host, port, database, user and secret. The other options are set through the API. This is
the body of `POST /api/v1/w/{ws}/connections`:

```json
{
  "name": "orders",
  "kind": "postgres",
  "secret_ref": "main.ops.orders_password",
  "options": {
    "host": "db.example.com",
    "database": "orders",
    "user": "krishiv_reader",
    "read.max_sessions": 8
  }
}
```

### Who can do what

The person who creates a connection owns it. An owner, or someone with `MANAGE` on the connection, gives access to it
with the grants routes, `/api/v1/w/{ws}/grants`. The [access model](../reference/identity/access.md) explains verbs and
grants.

| To | You need |
|---|---|
| See the connection with its host, port and database, and use it | `USE` on the connection |
| See and change every option, rename it, delete it | `MANAGE` on the connection |
| Change `host`, `port`, `tls` or `read.replica_host` | `MANAGE`, and `READ` on the secret, because the password is then sent to the new place |
| Name another secret | `MANAGE`, and `READ` on the new secret |

If you do not see a connection that others use, ask its owner for `USE`.

### Change or delete one

`PATCH` changes only what you send. An option sent as `null` goes back to its default.

Deleting a connection is final: it does not go to **Recently deleted**, and its grants go with it. The secret stays. A
connection that a catalog reads through cannot be deleted; the answer names the catalogs that you may see.

When a person leaves, their connections go to the person named to take over their objects.

## Storage credentials and external locations

> **Draft.** The API lists, creates, changes and deletes both. Nothing assumes the role or reads the bucket yet, so a
> wrong role or folder is not noticed when you save it, and no catalog or table uses a location. The console has no page
> for them.

A **storage credential** names an AWS role that reaches files in your own account. It holds the role's ARN, never a key.
An **external location** is one `s3://` folder and the storage credential for it. Both belong to a workspace.

Create the credential first, with `POST /api/v1/w/{ws}/storage-credentials`:

```json
{
  "name": "sales-files",
  "cloud": "aws",
  "identity": { "role_arn": "arn:aws:iam::123456789012:role/krishiv-sales" }
}
```

Then the location, with `POST /api/v1/w/{ws}/external-locations` and the `id` from the first answer as
`credential_id`:

| Field | Default | What it is |
|---|---|---|
| `name` | required | Its name, unique in the workspace |
| `url` | required | The folder: `s3://bucket/folder` |
| `credential_id` | required | The storage credential for the folder |
| `read_only` | `false` | Whether nothing may be written there |

Two locations of a workspace cannot overlap: neither may be the same folder as the other, or inside it. A location in the
bucket of the platform's own managed files is refused too.

| To | You need |
|---|---|
| Create a storage credential | `CREATE STORAGE CREDENTIAL` on the workspace |
| Create an external location | `CREATE EXTERNAL LOCATION` on the storage credential |
| See either one | `USE` on it. The role of a credential is shown only with `MANAGE` |
| Rename or delete either one, or make a location read-only | `MANAGE` on it |
| Change a location's `url` or `credential_id`, or allow writes again | `MANAGE` on the location, and `CREATE EXTERNAL LOCATION` on the storage credential |

A storage credential that a location uses cannot be deleted. A location that a catalog uses cannot be deleted or moved to
another folder, also while the catalog is in **Recently deleted**.
