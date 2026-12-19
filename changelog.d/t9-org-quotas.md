### Added
- A limit on the vCPUs an organization runs at once (`org_quotas`, `compute_vcpus`). A start or a larger size past it
  is refused with `KRISHIV_COMPUTE_QUOTA_EXCEEDED`. Without a row there is no limit.
