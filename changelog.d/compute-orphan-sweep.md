- Added: `serve` removes what a compute's backend still holds for members that are over, or that no member knows, 10
  minutes after they ended (or were first seen), looking at the start and every 5 minutes. A `compute.local_users` user
  held back with such a member is free again once nothing of the member is left. Each removal is an event of the
  compute (`MemberOrphanRemoved`), and `krishiv_platform_compute_orphan_objects` counts what is left. A
  backend call that does not answer within 2 minutes counts as a failed removal, and the sweep goes on.
