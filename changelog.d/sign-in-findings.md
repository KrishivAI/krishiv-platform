- Added: before the first admin is added, the sign-in page says that Krishiv is not set up yet and how to go on.
  `GET /api/v1/auth/methods` answers `setup_needed` then, and `console_url`, the console's own address.
- Fixed: opened at another address than the console's own, such as `127.0.0.1` for `localhost`, the pages before sign-in say
  that passkeys do not work there and link to the right address. They offered a passkey that always failed.
- Fixed: signing out in one browser tab also takes the other tabs to the sign-in page.
- Fixed: a new password of spaces only is refused. Passwords already set keep working.
- Fixed: after an invitation is accepted, the page shows the whole email address the person signs in with; before, only
  the masked one was shown. The answer of `POST /api/v1/auth/invitations/{code}:accept` has it in `email`.
- Fixed: a reload at the second step of a sign-in says why it starts again. The setup page gives the link's end with
  its day and time zone, and says what is missing in a link that was cut short.
- Fixed: removing yourself, or the last admin, from a workspace says what that means before you confirm.
- Changed: `POST /api/v1/auth/token` answers an unknown `grant_type` with `KRISHIV_UNSUPPORTED_GRANT_TYPE`.
