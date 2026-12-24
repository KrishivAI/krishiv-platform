- Added: `GET /api/v1/w/{ws}/runs/{run}/logs` reads the log of one task attempt, as pages of lines or, with
  `follow=true`, as a stream that goes on until the attempt has ended. A SQL task logs each statement's start and end
  and the task's end. The logs lie in the workspace's volume store; a workspace that has no volume for them yet has
  empty logs.
