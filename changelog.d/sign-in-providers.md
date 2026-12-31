- Internal: the table `sign_in_providers` holds the providers of sign-in methods an extension adds. Under `oidc_only`
  such a provider counts as a way in, together with the OIDC providers, while the running program has its method, so
  the rule that every organization admin keeps a way in covers both. No route and no page uses it yet.
- Upgrade: the migration adds one empty table and one view; it changes no existing row.
