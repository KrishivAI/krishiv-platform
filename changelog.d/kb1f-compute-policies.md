- Added: A workspace admin can keep compute policies (`/api/v1/w/{ws}/compute-policies`): per team or principal, the sizes,
  workload profiles, idle stop range and number of computes allowed.
- Added: a create, and a change of profile or idle stop, that a policy of the owner does not allow is refused with
  `KRISHIV_COMPUTE_POLICY_VIOLATION`. Existing computes keep running.
- Added: `GET /api/v1/w/{ws}/compute-policies/compliance` lists the computes that no longer meet their owner's policies.
- Upgrade: migration `20261221205400_compute_policies` adds the `compute_policies` table; no workspace has a policy until one is made.
