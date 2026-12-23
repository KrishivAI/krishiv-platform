- Added: The installation's own audit records can be read. On a self-hosted install, `GET /api/v1/org/system/audit` lists
  them for the admins of the organization that runs it, with the filters of the other two lists, and
  `GET /api/v1/org/system/audit/{record}` answers one. They are the records that belong to no organization: failed
  sign-ins before there was one, and the events of the installation's signing key. A read writes an audit record
  (`audit.search`) in the organization's list. In the console they are the Installation tab of Admin > Audit.
