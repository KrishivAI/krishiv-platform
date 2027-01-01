- Fixed: an agent activity row older than the records kept is refused with `422` and set aside, instead of being sent
  again for ever.
- Changed: a refused renewal of a session grant is counted in the access check refusals, and one refused because the
  sign-in ended is recorded in the audit log.
