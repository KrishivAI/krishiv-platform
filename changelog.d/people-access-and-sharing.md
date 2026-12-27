- Added: the Access page of a workspace also lists the people who belong to it only through a team, with the team and
  its role, and opens their page. `GET /api/v1/w/{workspace}/members?include=team_members` returns them, and `through`
  names the teams.
- Added: a person named on the Queries pages or in a request for access links to their page in Access.
- Changed: the People page of the organization also lists the workspaces a person reaches through a team, with the team.
- Changed: requests for access are a tab of the Access page, with who, what and why in one row and both buttons.
- Fixed: a compute can be shared: a grant on a compute (`RUN`) was refused with 404. Deleting a compute removes the
  grants on it.
- Fixed: the Queries pages name the compute of a query that the engine recorded, where they showed its stored id.
