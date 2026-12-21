- Identity: the store for workload token exchange. A new `trust_rules` table (per service principal: provider,
  issuer, claims, scope, workspaces, token lifetime, optional end), an `exchange` token kind that names its rule and is
  deleted with it, and the time a service principal was last reactivated. Exchange tokens act as their service
  principal and are not listed with the principal's own tokens; deleting a service principal deletes its rules. The
  expired sign-in sweep now also deletes ended API tokens. The exchange route itself comes in a later change.
