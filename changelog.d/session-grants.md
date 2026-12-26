- Internal: a compute can ask for a grant with the access check (`grant: true`), and renew and close it
  (`POST /internal/compute/v1/session-grants:renew` and `:close` on the compute-internal listener). A grant lives 10
  minutes from its open or last renewal, belongs to one session of one member for one principal, and only its SHA-256 is
  stored. A renewal decides `RUN` again. A grant not renewed for 24 hours is deleted. No engine asks yet.
- Internal: the outbox event `session.changed` says that a compute's session opened, and that it closed with the reason
  `client`, `expired`, `closed_by` or `member_gone` (`computes.md` section 10). Its `client` is null for now.
- Upgrade: migration `20261225110000_session_grants` adds the empty table `session_grants`.
