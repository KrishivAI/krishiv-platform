- Added: `USE` on a service principal, granted at `/api/v1/org/grants` beside `MANAGE`: its holder may have work run as
  the service principal. No role includes it, and an agent is never granted it. Each verb has its own audit record.
- Internal: the run-as decision (`krishiv_platform_access::run_as::RunAsCheck`, wired by `platformd::run_as`): asked
  when work is saved, each time it is dispatched and while it runs. No module asks it yet.
