- Added: an organization can send its invitations by email, through its own mail server. An
  administrator sets the server with `PUT /api/v1/org/mail` and tries it with `POST /api/v1/org/mail:test`; the
  password is stored sealed and never shown. The answer to an add, a new invitation or a reset says in `email` whether
  the mail server took the email, and always has the link to copy. Without a mail server everything works as before.
- Added: a sign-in reset is emailed only when the administrator names the person's address in `email_to`; without it
  the answer has the link and `email` says `not_requested`. The same holds for a new invitation of a person who was
  deactivated before.
- Changed: adding a person, a new invitation and a sign-in reset check again, in the same transaction as the change, that
  the caller is still an administrator and signed in.
- Fixed: a new invitation or a sign-in reset that is retried with the same `Idempotency-Key` is not done twice. The retry
  is `409` with the class `KRISHIV_ANSWER_SHOWN_ONCE`, and the first link stays valid.
- Changed: a one-use link that is still open ends when the person changes their password or signs in through the
  organization's identity provider.
- Changed: a change of the organization's sign-in method (`sign_in.methods`) ends the reset links that are still open.
  Invitations stay valid.
- Added: `[mail] daily_limit` in `platformd.toml` limits the emails of one organization a day (50 unless set).
- Upgrade: a mail server at a private address needs its host name in `KRISHIV_EGRESS_PRIVATE_HOSTS`.
