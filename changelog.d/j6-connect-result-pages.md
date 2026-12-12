- Added: a statement's result is read over Spark Connect: `GET /statements/{id}/result` answers pages of at most
  10,000 rows or 16 MiB, cut on a row boundary (a single larger row alone, `oversized_row`; one over 64 MiB is
  `KRISHIV_STATEMENT_ROW_TOO_LARGE`), with 64-bit integers, decimals, dates, times, timestamps and intervals as
  strings as Spark casts them, and nested values as JSON text. Column types come from the result's Spark schema
  (`interval hour to minute`, `time(3)`, `string collate UTF8_LCASE`); a type the console does not show is
  `422 KRISHIV_STATEMENT_TYPE_NOT_SHOWN`, naming it. Pages are read forward: the last page may be read again, an
  earlier one the compute has dropped is `409 KRISHIV_STATEMENT_PAGE_GONE`. A `running` statement's pages are
  answered as its rows come (before, `409 KRISHIV_STATEMENT_NOT_FINISHED`): a page waits up to 5 s and may be empty,
  with the same `next_page_token`; a statement that fails or is cancelled while read answers its end. A page the
  compute did not answer logs its cause, never the engine's text.
