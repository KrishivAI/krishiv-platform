- Added: a workspace setting `package_hosts`, the hosts that a task which installs packages may fetch them from (none
  by default). An admin of the workspace or of its organization sets it as a list of
  `{"name": "pypi.org", "port": 443}`; a list with a wrong host is refused whole, and each change is in the audit log.
  The sandboxes of `dbt` tasks read it.
