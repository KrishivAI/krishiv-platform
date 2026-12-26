- Added: a workspace can limit each person's and service principal's personal storage (`personal_storage`):
  `GET /api/v1/w/{workspace}/quotas` and `PUT /api/v1/w/{workspace}/quotas/{quota}/{holder}`. A commit that
  would go over the limit is refused with `quota_exceeded`.
- Added: on the cloud plans, the platform computes a SHA-256 digest of each day's audit records, per
  organization and workspace, and `GET /api/v1/org/audit/digests/{day}` returns it.
- Upgrade: two migrations add the `quotas`, `quota_usage` and `audit_digests` tables. Nothing to do.
