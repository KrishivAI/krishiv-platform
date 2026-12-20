- Added: `GET /api/v1/w/{ws}/me/capabilities` answers the console pages that are open to the caller in a workspace, the
  closed ones with a reason, and the kinds of object the caller may create. It asks the same access decision as the
  routes. The console builds its menu from it.
