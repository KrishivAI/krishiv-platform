- Security: `platformd` now has a second program certificate, `spiffe://<install>/platformd/manager`, for managing
  members on their admin service. It may act for nobody. A new member accepts it beside the statements certificate;
  `platformd` still presents the statements certificate everywhere.
- Changed: a new member starts with Flight SQL off (`krishiv.flightSql.enabled=false`): nothing in the platform calls
  it, and it shared the member's listener.
