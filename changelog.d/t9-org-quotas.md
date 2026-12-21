- Added: a limit on the vCPUs an organization runs at once (`compute_vcpus`). A start or a larger size past it is
  refused with `KRISHIV_COMPUTE_QUOTA_EXCEEDED`. Without a limit there is none.
- Added: `GET` and `PUT /api/v1/org/quotas` read and set the limit; the write needs `If-Match` and leaves an audit record.
- Added: on the `kubernetes` backend a compute's object, Pod and Service carry the label `krishiv.ai/owner`, the owner's id.
- Upgrade: migration `20261219123000_org_quotas` adds the `org_quotas` table; no organization has a limit until one is set.
