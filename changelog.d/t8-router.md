- Internal: design note for platform 0.2 topic T8 (router): the statement path on the compute (a third router name per
  compute, `endpoints.statements`, the statement-token route with its claims and credential rules, the member's
  cross-origin list) and the issuing certificates' renewal from the install root, run by housekeeping. `platformd`'s
  statement routes stay for computes without a public root. No behaviour change yet.
