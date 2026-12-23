- Changed: saved query and dashboard answers give people as `{id, kind, name}` and carry the caller's `privileges` (`READ`,
  `WRITE`, `MANAGE`) on the object, so a client can hide what the caller may not do. Alert answers do the same. The console's alert pages
  name the person who made an alert and offer only the changes the reader may make.
