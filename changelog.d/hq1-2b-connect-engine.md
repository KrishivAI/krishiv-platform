- Added: `platformd serve`'s statement engine calls a compute's member over Spark Connect with `platformd`'s
  program certificate (role `statements`) from the install authority, under the install root and checking the
  member's certificate name (`m-<member id>`, which members carry once the local compute loop issues their server
  certificates); before `platformd admin init` (no certificate yet) no call reaches a member. The
  statements' housekeeping runs in `serve` and asks the members about running statements over the same engine.
  Runs are still refused until the access decision is wired in.
