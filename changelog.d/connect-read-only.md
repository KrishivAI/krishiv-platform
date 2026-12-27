- Security: a statement on a compute runs in a session that only reads: it can no longer read files by path, and the
  compute's system tables show a person their own statements only. `${name}` in its text is no longer replaced by the
  compute's settings.
- Changed: `SET`, temporary views and every statement that writes are refused in a statement with
  `KRISHIV_STATEMENT_READ_ONLY`; each statement has a session of its own, so they had no lasting effect.
- Upgrade: statements need an engine with read-only sessions (0.3.2 or later; this release pins 0.4.0); on an older engine they are
  refused with `KRISHIV_COMPUTE_ENGINE_NOT_READ_ONLY`.
