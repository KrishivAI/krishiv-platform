- Fixed: the API document lists the time zones `PATCH /api/v1/me` takes (every IANA zone of tzdata 2026f, and
  `UTC`), and the server takes each of them whatever tzdata its database holds, so a client that follows the document
  no longer sends a time zone the server refuses.
- Fixed: the API document states the rest of what the server checks: an id's first character is `0` to `7` (26
  characters carry 130 bits and an id is 128), and an `Idempotency-Key` is 1 to 255 visible ASCII characters.
- Fixed: a password sign-in with a NUL in the address is a failed sign-in (unknown address), not a `500`.
- Fixed: the API document's workspace name leaves out the reserved names (`default`, `admin`, ...) and the form
  of an id again; the schema library dropped that part of the schema.
