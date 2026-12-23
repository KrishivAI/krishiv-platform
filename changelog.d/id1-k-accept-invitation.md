- Added: `POST /api/v1/auth/invitations/{code}:accept`: an invited person, or one with a reset code, sets a password,
  or opens the restricted session that registers their passkey, or is sent to the organization's OIDC provider,
  whichever the organization signs in with. The answer for a code that is unknown, used, withdrawn or expired is the
  same `404`, and calls are limited per client address.
- Added: `POST /api/v1/org/people/{person}:reset-credentials`: an admin deletes a person's credentials, ends their
  sessions and tokens, and gets a reset code, shown once.
