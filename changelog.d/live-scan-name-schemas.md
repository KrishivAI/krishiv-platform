- Fixed: the API document states the name rules of `PATCH /api/v1/me` (1 to 255 characters, no control character)
  and `PATCH /api/v1/org` (1 to 100 characters, no control or format character), so a client that follows the
  document no longer sends a name the server refuses.
