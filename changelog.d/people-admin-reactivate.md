- Changed: `POST /api/v1/org/people/{person}:reactivate` refuses an organization admin who would be active with no
  credential that `sign_in.methods` accepts (`409 KRISHIV_ADMINS_WOULD_LOSE_ACCESS`, `details.admins`). Take the
  admin role away first, reactivate the person and reset their sign-in.
- Fixed: deactivating a person with `reassign_to` while an administrator changes organization roles no longer risks a
  deadlock that fails one of the two requests.
