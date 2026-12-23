- Fixed: the console shows "New alert" and "New dashboard" only to people who may create one in the workspace, and the
  new alert page says so to anyone else. `GET /api/v1/w/{ws}/me/capabilities` lists the kinds `alert` and `dashboard`.
