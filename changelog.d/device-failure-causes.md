- Internal: when a device login fails inside, the log's cause names the step, and for a refused CLI token the kind of
  the refusal.
- Changed: a refused statement whose row was read later says that a `catalog` or a `schema` in the request
  may be the cause.
- Internal: a failed Docker test prints each container's state and host ports.
