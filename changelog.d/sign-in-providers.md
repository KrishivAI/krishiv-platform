- Internal: the table `sign_in_providers` holds the providers of sign-in methods an extension adds. Under `oidc_only`
  such a provider counts as a way in, together with the OIDC providers, while the running program has its method, so
  the rule that every organization admin keeps a way in covers both.
- Fixed: disabling or deleting a provider now waits for a change of `sign_in.methods` that began before the provider was
  there, so the two together cannot leave an organization admin without a way in.
- Security: the database role of the platform's background loops reads no issuer and no subject of people bound to a
  provider any more, only whom of which organization a row is about.
- Upgrade: the migration adds one empty table and one view and narrows that grant; it changes no existing row.
