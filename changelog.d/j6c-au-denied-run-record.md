- Added: a statement run refused for a missing `RUN` on the compute is written to the audit log as `compute.run`,
  outcome `denied`, with the caller, the compute, the refusal's chain and its support id; identical refusals past 10
  a minute are counted in one summary record. A refusal that cannot be recorded answers `unavailable`.
