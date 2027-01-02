- Changed: a member's own audit list leaves out requests by id that were refused because an object is hidden from them.
  Administrators see these records, now with the reason `hidden_object`.
- Changed: an agent can no longer be granted `CREATE`, as it already could not be granted `WRITE` or `MANAGE`. A
  `CREATE` grant that an agent already has gives it nothing.
