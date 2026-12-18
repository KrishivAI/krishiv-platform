<p align="center">
  <a href="https://krishiv.ai">
    <img src="docs/assets/krishiv-platform-banner.svg" alt="Krishiv Platform: the open lakehouse for humans and agents. Iceberg REST catalog, Spark SQL and PySpark, access control, MCP" width="100%">
  </a>
</p>

<p align="center">
  One copy of your data as Apache Iceberg tables, one Iceberg REST catalog and one access model, one Rust engine
  from a laptop to a cluster, used by the people, applications and AI agents that work with it.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg" alt="License: AGPL-3.0-only"></a>
  <img src="https://img.shields.io/badge/built_with-Rust-B7410E.svg" alt="Built with Rust">
  <img src="https://img.shields.io/badge/status-early-orange.svg" alt="Status: early">
  <a href="https://krishiv.ai"><img src="https://img.shields.io/badge/web-krishiv.ai-0A0B0C.svg" alt="Website: krishiv.ai"></a>
  <a href="https://app.codspeed.io/KrishivAI/krishiv-platform?utm_source=badge"><img src="https://img.shields.io/endpoint?url=https://codspeed.io/badge.json" alt="CodSpeed"/></a>
</p>

---

**Krishiv Platform is an open-source, self-hostable lakehouse platform with a built-in Apache Iceberg REST
catalog**, built around the [Krishiv Engine](https://github.com/KrishivAI/krishiv-engine), a batch and streaming
engine written in Rust that runs Apache Spark SQL and PySpark workloads over Spark Connect. The platform adds what is
needed around an engine: the catalog, computes that start on demand and stop when idle, sign-in and access control,
query history and a web console. People, teams and a Model Context Protocol (MCP) server for AI agents come after 0.1.

| | |
|---|---|
| **What** | A self-hosted lakehouse: your data as Apache Iceberg tables, a built-in Iceberg REST catalog, on-demand compute on the [Krishiv Engine](https://github.com/KrishivAI/krishiv-engine), sign-in, access control and a web console. |
| **Why** | One copy of the data and one access model for the people, applications and AI agents that use it, on machines you run. |
| **How** | Install it with Docker on one Linux machine ([Install](#install)), sign in, load the sample data and query it from the console. |

> **Status: early.** 0.1 is the first version: for one person on one machine, to try, not for production data. The
> [releases page](https://github.com/KrishivAI/krishiv-platform/releases) lists what is published. APIs, database
> schemas and configuration can change without notice. What is marked *(planned)* below is not in 0.1, even where part
> of its code is already in this repository.

## Contents

- [What 0.1 does](#what-01-does)
- [FAQ: why, what and how](#faq-why-what-and-how)
- [Features](#features)
- [Our contribution to open data infrastructure](#our-contribution-to-open-data-infrastructure)
- [Install](#install)
- [Build from source](#build-from-source)
- [Documentation](#documentation)
- [Contributing and security](#contributing-and-security)
- [Licence and trademarks](#licence-and-trademarks)

## What 0.1 does

On one Linux machine with Docker, 0.1 gives one person:

- a console, with sign-in by password and passkey (setup needs a browser that supports passkeys),
- workspaces, and computes that run the Krishiv Engine,
- sample data in Apache Iceberg tables, loaded with one button,
- a SQL editor for queries that read, with their results, and a history of the queries.

It does not do these yet:

- invite people, or manage teams, service principals and single sign-on,
- change data with SQL: a statement that writes, creates or drops is refused,
- serve the MCP server for agents,
- let PySpark, BI tools or other drivers connect to a compute from outside the install,
- keep tables in an S3-compatible store: they are in a folder of the install.

## FAQ: why, what and how

### Why does Krishiv Platform exist?

Most data is no longer typed in by people. It is produced by applications, sensors, machines and, more and more,
by AI agents, and it is read by them too. Data platforms were designed for analysts running queries by hand, with
agents added later through side doors: a shared service account, a copied extract, a key pasted into a prompt.

We think the next generation of data platforms has three kinds of users from the first day:

- **Humans**: analysts, engineers and data scientists working in SQL, Python and notebooks.
- **Agents**: AI assistants and autonomous programs that query, explain and change data on someone's behalf.
- **Robots**: machines and devices that produce large volumes of data and, increasingly, consume it to decide
  what to do next.

All three should work on one copy of the data, in open formats, with one access model and one audit trail, and
without paying for capacity they do not use. Krishiv Platform is built towards that, and 0.1 is the first step.

### What is Krishiv Platform?

It is a self-hostable server (`platformd`) and a web console that together provide:

- **Krishiv Catalog, an Iceberg catalog**: powered by Apache Iceberg, it serves the Iceberg REST catalog API. Catalogs,
  schemas and tables sit under one access model. Views and volumes are *(planned)*.
- **Computes**: Krishiv Engine servers that the platform starts and stops for a workspace.
- **Identity and access**: sign-in, sessions and personal tokens, and a check of the caller's access on each request.
  People, teams and service principals are *(planned)*.
- **Records**: query history and metrics. A readable audit trail is *(planned)*.
- **An MCP server for agents** *(planned)*: agents sign in, call tools and run queries under their own grants, and
  every call is recorded.

This repository is the open edition, licensed under the AGPLv3. A managed cloud edition is a separate product; its
code is not here.

### How does it work?

<p align="center">
  <img src="docs/assets/architecture.png" alt="Krishiv Platform architecture: people, tools, AI agents and Iceberg clients reach platformd, the control plane with identity, access, Krishiv Catalog (Iceberg REST), compute manager, MCP server and records over PostgreSQL; a router passes connections to Krishiv Engine computes, which read and write Apache Iceberg tables in your object storage" width="100%">
</p>

The picture shows the whole design, and much of it is planned. 0.1 has no MCP server, teams, service principals, single
sign-on, views, volumes, `UNDROP`, router, isolated computes or S3-compatible storage for tables.

1. Everyone comes through the same front door, and each request is checked by the same access decision. In 0.1 people
   use the console and the API, and Iceberg clients use the REST catalog with a token. Agents and drivers are
   *(planned)*.
2. `platformd` is the control plane. It keeps metadata in PostgreSQL, where every tenant table is under forced
   row-level security, so one organization's rows are never visible to another's queries.
3. Queries run on computes: Krishiv Engine servers that `platformd` reaches over Spark Connect. In 0.1 a compute is a
   process inside the `platformd` container, running as the same system user, so it is not isolated from the platform.
   Isolated computes and a router for drivers are *(planned)*.
4. Data stays in your storage as Apache Iceberg tables. In 0.1 that is a local folder. Any S3-compatible store, with
   short-lived keys scoped to one prefix, is *(planned)*.

### What is an Iceberg REST catalog, and why does it matter?

Apache Iceberg is an open table format: a table is a set of data files plus metadata that records its schema,
partitions and snapshots. A catalog tracks where each table's current metadata is. The Iceberg REST catalog is the
open, standard API for that catalog, so any engine or library that speaks it can find and commit to the same tables.
Krishiv Catalog serves this API, and the tables are plain Apache Iceberg tables, so they are not tied to Krishiv. In 0.1
the table files are in the install's own folder, which tools outside the install cannot reach.

### Is Krishiv Platform open source?

Yes. The platform is licensed under the GNU AGPLv3 and the Krishiv Engine under Apache-2.0. You can self-host the
whole stack. A managed cloud edition is a separate, optional product.

### Is it compatible with Apache Spark?

Queries run on the Krishiv Engine, which accepts Spark SQL and PySpark through Spark Connect. Compatibility is
tracked in the [engine's repository](https://github.com/KrishivAI/krishiv-engine). Through the platform, 0.1 runs SQL
that reads; connecting PySpark to a platform compute is *(planned)*. Krishiv is not affiliated with or endorsed by the
Apache Software Foundation.

### Do I need the cloud?

No. The open edition runs on your own machine, as a Docker Compose project with its dependencies. The managed cloud
edition is optional.

### Can I use it today?

You can try it with the sample data once a release is on the
[releases page](https://github.com/KrishivAI/krishiv-platform/releases), or build it from source. Do not put production
data in it yet.

## Features

What has no *(planned)* mark is in 0.1.

### Iceberg catalog and storage

- Krishiv Catalog, powered by Apache Iceberg: catalogs, schemas and tables.
- Names that are case-insensitive and case-preserving, compared under Unicode normalization.
- An Iceberg REST catalog endpoint, for clients that sign in with a token. In 0.1 such a client can
  read the catalog, not the tables' files.
- Sample data, loaded on request.
- Views, functions, and volumes for files with resumable uploads *(planned)*.
- `UNDROP` for tables, schemas and catalogs *(planned)*.
- Storage on any S3-compatible object store, with temporary keys scoped to a single prefix *(planned)*.

### Compute

- Computes that run Krishiv Engine servers: created, edited, started, stopped, restarted and deleted through the API
  or the console.
- Start on demand when a query needs a stopped compute, and stop after an idle time.
- Resizing, enforced limits on CPU and memory, and a separate system user or container for each compute *(planned)*.
- A router that passes encrypted connections from drivers through to the right compute *(planned)*.

### Identity and access

- A setup link for the first administrator, and sign-in with a password and a passkey. There is no one-time code as a
  second step in 0.1.
- Sessions and personal tokens that their owner can list and revoke.
- Workspaces that can be renamed, and soft delete with restore through the API.
- People and invitations, teams and service principals *(planned)*.
- Single sign-on *(planned)*.
- Managing grants and roles, and `access explain`, which says why an action was allowed or refused *(planned)*.

### Agents *(planned)*

- An MCP server over streamable HTTP with OAuth sign-in, bound to the signed-in principal.
- Tools such as `server_status` and `run_query`, under the caller's own grants and with caps on what a query may
  return.
- `system.ai.agent_activity`: one row for every tool call an agent makes.
- Agents as principals with an owner, their own credentials and a suspend switch.
- Proposals that a person approves before an agent's change takes effect.

### Observability and records

- Query history for running and finished queries, in the API and the console.
- Structured JSON logs and Prometheus metrics.
- A public list of audit actions. Reading the audit trail in the API or the console is *(planned)*.

### Console

- Setup, sign-in and passkeys.
- A SQL editor, and query history with the details of each query.
- Computes: list, create, edit and watch their state.
- People, teams, service principals and access *(planned)*.

### Built to be trusted

- Written in Rust, with forced row-level security on every tenant table in PostgreSQL.
- Outbound calls to addresses taken from data go through one checked client.
- The public API is described in OpenAPI and checked in CI. The description also lists routes that 0.1 does not serve
  yet.
- Open source under the AGPLv3; the parts other tools should embed are under Apache-2.0.

## Our contribution to open data infrastructure

We build on open standards and give back to them:

- **Open table formats.** Data is stored as Apache Iceberg tables in your own storage. There is no proprietary format
  to export from.
- **Open protocols.** Computes speak Spark Connect and the catalog speaks Iceberg REST. Agents will use the Model
  Context Protocol *(planned)*.
- **Open engine.** The [Krishiv Engine](https://github.com/KrishivAI/krishiv-engine) is Apache-2.0: a Rust engine
  for Spark SQL and PySpark workloads, from one laptop core to a cluster, with batch, streaming and incremental
  processing in one engine.
- **Open platform.** The platform in this repository is AGPLv3, so improvements to a hosted copy stay open too.
  Pieces meant to be shared, such as the MCP tool vocabulary, are Apache-2.0 so that other projects can adopt them.
- **Agents as first-class, accountable users.** We are working in the open on how agents should sign in, what they
  may touch, how their actions are recorded and when a person must approve them.
- **Ready for machine-generated data.** We expect robots and devices to produce and consume more and more data.
  An efficient engine, computes that only run when used, and open formats keep that affordable and portable.

## Install

You need Docker 24 or later with Docker Compose 2, `curl`, 10 GB of free disk and 4 GB of memory. The images are for
Linux on x86-64 and ARM.

Download `install.sh` from the [releases page](https://github.com/KrishivAI/krishiv-platform/releases), read it, and
run it. It needs no `sudo`. Its files go to `~/krishiv`, and the data to Docker volumes:

```text
sh install.sh
~/krishiv/krishiv setup --open
```

The second command opens the setup page in your browser, where you make the first administrator with a password and a
passkey. On a machine without a browser, `~/krishiv/krishiv setup --print` prints the link instead. The console is at
`http://localhost:8470` and can be reached from this machine only.

The installer checks the compose file it downloads by SHA-256, and by signature when `cosign` is installed. That file
names every image by its digest. Read
[what an install starts](docs/reference/install.md) for what this form does not separate or limit.

## Build from source

You need `git`, `rustup` and a C toolchain. The Rust version is pinned in `rust-toolchain.toml`, and `rustup`
installs it on the first build.

```text
git clone https://github.com/KrishivAI/krishiv-platform
cd krishiv-platform
cargo build --workspace
cargo run -p platformd -- --help
```

The tests need a PostgreSQL server; [CONTRIBUTING.md](CONTRIBUTING.md#set-up-and-build) shows how to start one.
The console is in `ui/` and uses `pnpm`; see [ui/README.md](ui/README.md).

## Documentation

The [docs](docs/index.md) describe each feature as it merges; a page about something not served yet starts with a
**Draft** note. Engine documentation, including the SQL reference, is in the
[engine's repository](https://github.com/KrishivAI/krishiv-engine) and at [krishiv.ai](https://krishiv.ai).

## Contributing and security

- [CONTRIBUTING.md](CONTRIBUTING.md): setup, checks, pull request rules and the contributor licence agreement.
  Outside contributions are not accepted until the agreement text is published.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- [SECURITY.md](SECURITY.md): report a vulnerability privately, never in a public issue.

Problems in query results, SQL or Spark compatibility belong to the
[engine's repository](https://github.com/KrishivAI/krishiv-engine).

## Licence and trademarks

The platform is licensed under the GNU Affero General Public License, version 3 only ([LICENSE](LICENSE)). The
paths listed in [`licensing.toml`](licensing.toml) are under Apache-2.0 instead ([LICENSE-APACHE](LICENSE-APACHE));
[NOTICE](NOTICE) names the files copied from other repositories. The Krishiv Engine is a separate repository under
Apache-2.0.

"Krishiv", "Krishiv Engine", "Krishiv Platform", "Krishiv Catalog" and the Krishiv logo are covered by
[TRADEMARKS.md](TRADEMARKS.md), not by either licence. Apache Spark, Apache Iceberg, Spark and Iceberg are
trademarks of the Apache Software Foundation. PostgreSQL, Docker and other names are trademarks of their
respective owners. Krishiv is not affiliated with or endorsed by any of them.
