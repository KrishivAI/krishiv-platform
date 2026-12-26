- Internal: a push to main runs the test suite and the light checks only. The merge queue has run the whole gate on
  the same commit, and nightly runs it on main once a day. `cargo xtask release-check` counts the merge queue's
  `gates-ready` only.
