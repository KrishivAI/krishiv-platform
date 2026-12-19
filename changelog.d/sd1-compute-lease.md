- Fixed: a compute claimed by a `platformd` whose clock was ahead is no longer held until real time catches up.
  `platformd` logs a line when it takes a claim over for this reason, for computes and for housekeeping work.
