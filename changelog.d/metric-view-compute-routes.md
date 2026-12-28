- Added: the compute-internal listener takes a metric view's definition from a member's engine: create or replace,
  load and drop by name under `/internal/compute/v1/w/{workspace}/metric-views`, for the owner of an open
  statement and with that person's grants. Records hold counts only, never the definition. Like the rest of the
  listener it is closed until the production token verifier lands.
