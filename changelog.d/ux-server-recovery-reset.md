- Added: `POST /api/v1/me/credentials/recovery:regenerate` makes ten new recovery codes and ends the old ones; a
  console session only, and `409 no_second_step` without a passkey or one-time code.
- Added: the invitation page's `Invitation.purpose` (`invite` or `reset`), and the routes
  `POST /api/v1/org/service-principals/{sp}:deactivate` and `:reactivate` in the API description (their handlers
  come with the service principal handlers).
