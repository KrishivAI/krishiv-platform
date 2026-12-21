- Internal: `krishiv-platform-api` has `StatementStarts` and `StatementReads`, which let a module with no engine start
  statements, or run one that only reads and take its first rows, as its caller through the statement routes' own
  `RUN` decision, rows and start gate; computes answers both. Statement parameters are platform types
  (`krishiv-platform-types::parameter`). A statement's and its rows' `Debug` show counts, never the text, a
  parameter's value or a cell.
