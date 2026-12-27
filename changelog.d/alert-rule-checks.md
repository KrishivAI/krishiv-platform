- Fixed: alert rules are now checked. Every 60 seconds the server evaluates each enabled rule on long queries, failed
  queries, waiting in the queue, stopped computes and refused access, and records its events. A rule that was listed as
  `ok` before was never checked.
- Fixed: a compute that stops because of a stop request, a delete or a missing certificate now records that in its
  events, as an idle stop and a crash loop already did.
