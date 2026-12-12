- Security: `platformd`'s log lines about a failed database call give the kind of failure, the SQLSTATE and the names of
  the constraint and the table, not the database's own message, which can quote a stored value.
- Security: the documentation says to use `krishiv setup --print` on a machine other people use, where `--open` shows
  the setup link to other accounts, and the agent onboarding page asks about that
  first. It also says how to retire a stolen signing key by hand.
- Security: the documentation says how to run `platformd` behind a reverse proxy (`KRISHIV_PUBLIC_TRUSTED_PROXIES`,
  `KRISHIV_PUBLIC_TRUSTED_NETWORKS`, `KRISHIV_PUBLIC_FORWARDED_HEADER`). Without those settings one caller's
  requests can lock sign-in for everyone while they last and for up to 10 minutes after.
- Internal: the types that hold a setup link's code or a password leave them out of `Debug`.
