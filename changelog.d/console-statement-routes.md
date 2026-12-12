- Internal: the console's temporary statement routes (preview): run a statement on a compute (starting it when
  stopped), read its state, read its result one JSON page at a time from the compute, and cancel it. Rows are
  never kept by the platform; an engine's error message is answered and never stored. Statement ids carry the
  `stmt_` prefix.
- Internal: the housekeeping loop asks each running statement's engine about it every minute, so a statement whose
  replica ended is kept and its row ends as the engine says; a removed row's engine session is freed.
