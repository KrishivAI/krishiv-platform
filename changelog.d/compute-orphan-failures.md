- Added: `krishiv_platform_compute_orphan_failures_total` counts the steps of the compute orphan sweep that failed, by
  `step` (`look`, `remove`, `record`). A removal whose event could not be written is written by the next sweep.
