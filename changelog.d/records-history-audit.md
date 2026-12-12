- Added: the records tables: query history (`query_history`, `ingest_positions`) and the audit records of a
  workspace, an organization and the install, with retention settings and legal holds, partitioned by day and
  positioned by the relay.
- Security: many identical denials are counted per minute and summarised instead of written one record each, so a
  flood of refused calls cannot fill the audit tables; the cross-organization role reads a records table's tenancy,
  key, partition and position columns only and writes under one holder's settings.
