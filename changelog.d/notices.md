- Added: notices. `GET /api/v1/me/notices` lists what happened to you (a passkey added, a share received, a request for
  access received, approved or declined) and `POST /api/v1/me/notices/{notice}:dismiss` dismisses one.
- Upgrade: the migration adds the table `notices`. It is empty and changes no existing row.
