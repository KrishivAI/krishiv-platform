- Fixed: a grant on a tag's value (`tag/<id>=<value>`) finds the value whichever Unicode form it is written in.
- Fixed: a change that loses a deadlock or waits too long for a lock on access data answers `503` ("Send the request
  again.") instead of `500`.
- Changed: purging a table finds its tags by an index instead of reading every tag assignment of the workspace.
- Upgrade: one migration rebuilds an index of `tag_assignments`; there is nothing to do.
