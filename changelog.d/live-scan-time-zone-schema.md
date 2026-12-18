- Fixed: the API document lists the time zones `PATCH /api/v1/me` takes (every IANA zone of tzdata 2026f, and
  `UTC`), and the server takes each of them whatever tzdata its database holds, so a client that follows the document
  no longer sends a time zone the server refuses.
