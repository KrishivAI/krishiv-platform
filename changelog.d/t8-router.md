- Internal: design note for platform 0.2 topic T8 (router): the statement path on the compute (a third router name per
  compute, `endpoints.statements`, the statement-token route with its claims and credential rules, the member's
  cross-origin list) and the issuing certificates' renewal from the install root, run by housekeeping. `platformd`'s
  statement routes stay for computes without a public root.
- Added: `platformd serve` renews the install authority's issuing certificates from its root, 30 days before they end,
  without a restart; running compute members take the new certificates. Each renewal writes an
  `install_authority.renew` install record. A failed renewal is logged and counted at its first run
  (`krishiv_platform_install_authority_renewal_failures_total`), and
  `krishiv_platform_install_authority_issuers_not_after_seconds` says until when everything works.
- Fixed: `platformd serve` starts when the install authority's issuing certificates ended while it was down (or were
  signed by a clock that was ahead and are not valid yet), and renews them at once; before, the start stopped with
  `install_authority_expired`.
- Added: a due renewal is refused (`result` `clock`) while the machine's clock is more than an hour from the
  database's.
