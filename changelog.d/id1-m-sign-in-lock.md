- Fixed: a `PUT` of `sign_in.methods` and a credential delete at the same time can no longer together leave
  someone who is already an organization admin with no way to sign in; whichever comes second is refused with `409`.
  An admin whose role is granted while the change is running is not covered yet.
- Changed: the console says that a session ends after 7 days whatever `session.idle_minutes` is.
