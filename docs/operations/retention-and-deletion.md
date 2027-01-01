---
description: "How long the Krishiv Data Platform keeps records, what removes them, what a legal hold stops, and what deleting a workspace removes."
---

# Retention and deletion

> **Draft.** The periods, the hourly work and legal holds below are in the store. No API route and no console
> page sets a period or a legal hold yet, so an install runs on the default periods.

## How long records are kept

The open edition keeps:

| Records | Kept for |
|---|---|
| Audit records of a workspace and of the organization | 90 days |
| Audit records of the installation itself | 365 days |
| Query history, query diagnoses and lineage events | 90 days |
| The record of a shared query result, without its rows | 90 days after the share ended |

A table with an Iceberg copy keeps at most 30 days in the database for every record except audit records; an
older row inside its period leaves only after it has been exported.

A workspace's own period takes the place of the organization's, and the organization's takes the place of the
default.

## What removes records

`platformd` does both parts of the work every hour.

- **Rows.** Rows older than their period are deleted in batches. Each step that removes rows of an organization
  or a workspace writes a `retention.apply` audit record with the number of rows per table.
- **Days.** The records tables are divided by UTC day. A day is dropped as a whole once every period that
  applies to the table has passed it, and never before it is 8 days old. Each drop writes a
  `records.partition_drop` record. The installation's own audit records leave only this way.

## Legal holds

While an organization has a legal hold, none of its records are deleted, however old they are. No day of a table
that holds organizations' records is dropped either, for any organization, until the hold is lifted. Rows of
organizations without a hold are still deleted.

A legal hold also keeps a deleted workspace of the organization: its rows, and the files of its tables and volumes,
stay until the hold is lifted.

A drop and a hold take turns: a hold placed while a day is being dropped waits for the drop to finish, and a day
is not dropped while a hold is being placed.

## Deleting a workspace

A deleted workspace can be restored for a grace period. When it ends, the workspace's files and rows are deleted and
cannot be brought back. What exactly goes, and what a purge does not remove, is listed under
[creating, deleting and restoring a workspace](../reference/tenancy/index.md#creating-deleting-and-restoring-a-workspace).

The files go through the purge of the trash, which has a safety stop for the whole install: when more than 50 tables and
volumes, or more than 5 TB, would be deleted at once, it deletes none of them and waits. A deleted workspace with more
than that reaches it. See what waits, check that it should go, and release it with the time the first command prints:

```bash
platformd purge held
platformd purge release <time>
```
