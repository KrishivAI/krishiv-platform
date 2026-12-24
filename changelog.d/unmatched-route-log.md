- Fixed: a request no route matches (a `404`, or a refusal before routing) now logs its route: the path with every
  segment after a known `/api/v1/<scope>` written `*`, so a setup, invitation or device code is never logged.
