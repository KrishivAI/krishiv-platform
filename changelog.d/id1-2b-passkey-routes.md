- Added: passkeys over HTTP: `POST /api/v1/auth/passkey:begin` and `:finish` (a passkey alone, or the second step
  after a password with the step's cookie) and `POST /api/v1/me/credentials/passkey:begin` and `:finish`
  (registration from a console session; a restricted setup session becomes full and gets its ten recovery codes).
  `platformd serve` makes the relying party from the console's address; an address WebAuthn refuses (an IP address)
  leaves the four routes answering `503`. New classes `KRISHIV_PASSKEY_SIGN_IN_OFF`, `KRISHIV_PASSKEY_REFUSED`,
  `KRISHIV_PASSKEY_EXISTS`.
