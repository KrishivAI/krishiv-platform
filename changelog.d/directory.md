- Added: a plug-in of a build can keep people and teams in step with a directory outside the platform
  (`krishiv_platform_identity::directory`): it adds, renames, deactivates and reactivates people, changes their address,
  and makes and changes teams, with the rules and the audit records of the admins' routes. A person or a team who is
  there already is linked only when the plug-in asks for it. The admins' routes that would rename a linked
  person or team, change a linked team's members, delete it, or reactivate a linked person answer
  `409 KRISHIV_MANAGED_BY_DIRECTORY`; an admin can still deactivate the person. The standard build has no such plug-in.
- Upgrade: the migration adds one empty table, `directory_links`; it changes no existing row.
