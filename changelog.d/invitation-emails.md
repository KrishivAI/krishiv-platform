- Added: an organization can send its invitations and sign-in resets by email, through its own mail server. An
  administrator sets the server with `PUT /api/v1/org/mail` and tries it with `POST /api/v1/org/mail:test`; the
  password is stored sealed and never shown. The answer to an add, a new invitation or a reset says in `email` whether
  the mail server took the email, and always has the link to copy. Without a mail server everything works as before.
- Added: `[mail] daily_limit` in `platformd.toml` limits the emails of one organization a day (50 unless set).
- Upgrade: a mail server at a private address needs its host name in `KRISHIV_EGRESS_PRIVATE_HOSTS`.
