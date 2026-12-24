- Removed: the workspace settings `run_code`, `kernel_secrets`, `kernel_internet`, `results.download_max_rows` and
  `statement.read_threshold_bytes`. No part of the platform reads them yet, so setting one changed nothing;
  `GET` and `PUT` now answer `404`, as for any other unknown key.
