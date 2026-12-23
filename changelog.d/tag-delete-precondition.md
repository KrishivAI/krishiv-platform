- Added: `DELETE /api/v1/w/{ws}/tags/{tag}` takes the tag's `version` in `If-Match` and answers `412`, deleting
  nothing, when the tag has changed since. Without `If-Match` it deletes the tag, as before.
