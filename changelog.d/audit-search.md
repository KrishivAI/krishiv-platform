- Added: The audit trail can be searched. `GET /api/v1/w/{ws}/audit` lists a workspace's audit records, newest first:
  every record for an admin of the workspace or of the organization, and their own for any other member.
  `GET /api/v1/org/audit` lists the organization's own records, for its admins. Filters: `principal`, `actor`,
  `action` (or the start of one, such as `compute.`), `object_kind`, `object_id`, `outcome`, `from` and `to`. A search
  covers the last 24 hours unless it says otherwise, and at most 31 days.
- Added: `GET /api/v1/w/{ws}/audit/{record}` and `GET /api/v1/org/audit/{record}` answer one audit record.
- Added: Reading other people's audit records writes an audit record (`audit.search`) with the filters used, one for
  each page. Reading your own does not.
