- Fixed: the console's theme choice is saved again: it sent `If-Match` as a bare number, which the server refuses with
  `400 invalid_request`; it now sends the quoted version.
- Internal: the console's API stub carries the organization, profile and access operations its pages are built on.
