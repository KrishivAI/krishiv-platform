- Changed: `PUT /api/v1/org/role-bindings/{principal}` refuses to make an active person an organization admin when
  they have no credential that `sign_in.methods` accepts (`409 KRISHIV_ADMINS_WOULD_LOSE_ACCESS`,
  `details.admins`), also while that setting is being changed. A person who has not accepted their invitation yet
  can still be made one.
- Fixed: a `PUT` of `sign_in.methods` to `password_and_second_step` now counts an organization admin who has only a
  password, and no open enrolment window, as having no way to sign in.
