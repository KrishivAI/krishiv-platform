- Fixed: a succeeded statement's result can be downloaded: `GET /statements/{id}/result?download=csv|parquet` answers
  the whole result as one file, read from its compute page by page and never stored (before, `400 invalid_request`).
  CSV is RFC 4180 with a header row, where `NULL` is an empty field and an empty string is `""`; Parquet has the
  engine's own types. The SQL editor's **Download** menu offers both. Every download leaves one `result.download`
  audit record, written before the first byte.
- Added: `results.download_max_rows` (1,000,000 rows unless a workspace admin sets it) is enforced. A result known to be
  larger answers `422 KRISHIV_RESULT_DOWNLOAD_TOO_LARGE`, and one whose first page the compute no longer holds
  `409 KRISHIV_RESULT_DOWNLOAD_START_GONE`. One that passes the limit on a later page, or whose compute
  drops a page, ends as a broken transfer, never as a file that looks whole, and counts in
  `krishiv_platform_result_download_cut_total`.
