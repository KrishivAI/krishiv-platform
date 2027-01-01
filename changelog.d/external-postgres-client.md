- Internal: `krishiv-platform-external-postgres`, the client for a customer's Postgres. It signs in with SCRAM-SHA-256
  only, with channel binding where the server offers it, and sends nothing to a server that asks for the password in
  cleartext, for MD5 or for another method. The role `external` uses it.
