- Internal: the store for workload token exchange. A `trust_rules` table (per service principal: provider, issuer,
  claims, scope, workspaces, token lifetime, optional end), an `exchange` token kind that names its rule and is deleted
  with it, and the time a service principal was last reactivated. Exchange tokens act as their service principal and
  are not listed with the principal's own tokens; deleting a service principal deletes its rules. The exchange route
  itself comes in a later change.
- Changed: the expired sign-in sweep also deletes API tokens whose end has passed.
- Upgrade: a migration adds the empty table `trust_rules` and the columns `api_tokens.rule_id` and
  `principals.reactivated_at`; nothing to do.
