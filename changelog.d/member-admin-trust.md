- Security: `platformd` now manages a new member (sessions, drain, probes) with its manager certificate, which may act
  for nobody. Each member's row records which program certificates its engine takes, and `platformd` never tries the
  other one after a refusal.
- Changed: a member started before this release keeps the statements certificate until its compute is next started.
  With the router on it is replaced without a stop; with it off, restart the compute. `platformd` names these members
  in one log line at its start. At its next start such a member is configured to accept both the statements and the
  manager certificate.
