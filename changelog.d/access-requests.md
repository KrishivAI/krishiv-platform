- Added: ask for access. A person who sees an object but may not use it asks for verbs on it with
  `POST /api/v1/w/{ws}/access-requests`; who holds `MANAGE` on the object lists the open requests, approves one (which
  makes the grant) or declines it. A refusal on a volume's files names the object and its owner in
  `details.access_request`.
- Upgrade: the migration adds the table `access_requests`. It is empty and changes no existing row.
