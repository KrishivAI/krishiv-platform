- Changed: the console and the server's error messages use plainer sentences across People, Teams, tokens, service
  principals, agents, Access, profile, sign-in, invitations, SQL, Queries and sample data. A failed page says what
  happened and what to do, and an admin's reset of a sign-in is worded as a reset, not as an invitation.
- Added: the console's Help menu links to the open source notices of the packages it ships.
- Added: a service principal's page suspends and reactivates it, and lists the workspaces where it has a role.
- Added: Access offers the missing USE grant on the schema or catalog above an object, ready to give; objects read as
  "table main.ops.readings", and a name of three parts is taken as a table.
- Changed: the idle time of a console session is chosen from a list in words instead of typed in minutes.
- Changed: the SQL page's catalog tree names each kind in words, says what an empty or failed list means, and has an
  Insert button on the chosen row, so a name reaches the query without a double click.
- Changed: a mistyped code on the CLI sign-in page stays in the field with what to do, and an expired one offers to type
  another.
- Fixed: the console's start page opens a workspace that is ready. When the only one is still being created it says so
  and opens it once it is ready, and an organization admin can start the creation again there.
- Fixed: on a phone, a person with nothing to do no longer shows an empty Actions line in People.
- Fixed: the New compute form refuses a name that starts with a digit, as the server does, and says so at the field.
