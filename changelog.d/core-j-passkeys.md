- Added: passkeys (WebAuthn, `webauthn-rs` 0.6.2). Registering one's own passkey from a restricted session turns it
  into a full session in the same transaction, clears the enrolment window and, for the first second step, answers
  the ten recovery codes once; the same authenticator twice is refused. A passkey is the second step after a
  password (a refused assertion counts against the step's five tries) or signs in alone (the authenticator names the
  person); a counter that went backwards is refused, and a sign-in writes the counter and backup state back. Each
  challenge answers once and only for the person or step that began it; none under `oidc_only`.
  No route answers yet; mounting follows.
- Upgrade: a migration adds the table `passkey_ceremonies` (a challenge between its begin and its finish, five
  minutes); nothing to do.
