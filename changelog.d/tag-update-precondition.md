- Added: a governed tag has a `version`, also its `ETag`. `PATCH /api/v1/w/{ws}/tags/{tag}` takes it in `If-Match` and
  answers `412` when the tag has changed since, so two people who save allowed values at the same moment do not
  lose one. Without `If-Match` the last write wins, as before.
