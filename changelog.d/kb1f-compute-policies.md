- Added: A workspace admin can keep compute policies (`/api/v1/w/{ws}/compute-policies`): per team or principal, the sizes,
  workload profiles, idle stop range and number of computes allowed. They are not enforced yet.
- Upgrade: migration `20261219160000_compute_policies` adds the `compute_policies` table; no workspace has a policy until one is made.
