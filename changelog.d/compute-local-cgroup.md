- Added: the `local` compute backend's delegated-cgroup form (`LocalConfig::cgroup`): each member runs in a
  cgroup of its own with its size's memory (no swap, whole-member OOM kill) and CPU limits and a process bound, is ended by
  `cgroup.kill` (children that left the process group included, and those of a member adopted after a
  `platformd` restart), outlives a `platformd` restart and is adopted only while it is in its cgroup.
