- Added: grants, requests for access and `access:explain` take an object by its name, such as `table/main.ops.readings` or
  `compute/etl`, for every kind of object that takes grants; ids work as before. A name you may not see gets the same
  answer as one that does not exist. The console's access pages take these names too, also with parts in backquotes.
- Changed: the role `operator` can make saved queries, dashboards and branches of the workspace, and
  `GET /api/v1/w/{ws}/me/capabilities` says so. An admin can grant `CREATE` of saved queries and dashboards by itself.
- Fixed: a grant of `CREATE` on a workspace, such as `CREATE` of computes or jobs, now lets its holder, if in the
  workspace, make that kind of object. Before, the grant was stored but only a role counted. Operators can also install the sample data.
- Fixed: after a grant on data, a role or a membership is taken away, the next statement of that person that needs it is
  refused. Before, a compute could still read a table for up to about 30 seconds. A statement, a table load or an
  agent's query that waits for its compute to start is checked again when the compute is ready, also for the
  session or token it was sent with: it does not run after you sign out. A job run that had already been asked for can
  still read for that time.
- Upgrade: operators of a workspace can now make saved queries, dashboards and branches, and grants of `CREATE` on a
  workspace that had no effect now work. Check who has the role and these grants if that is not what you want.
