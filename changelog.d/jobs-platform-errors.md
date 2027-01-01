- Added: the audit record of a table write made by a compute names the compute, and the statement or the job and its run
  that made it. When the same principal had more than one of them open on that compute, only the compute is named.
- Fixed: a job whose `UPDATE`, `DELETE` or `MERGE` the engine does not support fails with the engine's own error, not with
  an unknown outcome, and its retries apply.
- Fixed: the refusal of a write on a compute with an engine before 0.4.0 no longer says that a restart helps.
- Fixed: when a sign-in with an identity provider meets a database that is down, the answer is `503`, not `500`.
- Fixed: an engine that does not answer a cancel or a release, and a stored value that cannot be read, leave their cause in
  the server's log.
- Changed: the documentation of budgets says how late an alert comes.
