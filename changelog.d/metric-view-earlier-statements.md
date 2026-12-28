- Fixed: a retried create or replace of a metric view that a later replacement has overwritten answers the current
  view and writes nothing; a create-if-not-exists over a taken name checks the request like a create.
- Upgrade: a migration adds the list of a metric view's earlier statement ids (the last 100 are kept).
