- Added: the notebook page, `/w/{ws}/notebooks/{file}`: SQL, Python and Markdown cells with Jupyter's keys,
  autosave at most every 5 s with the version read (a newer version stops the saving with "Reload"), read-only
  with the editor's name while someone else edits, and SQL cells that each run as a statement of their own
  on the notebook's compute.
- Added: Python cells on the notebook page run on the session's kernel through the relay's socket: the kernel's
  start stages with their times, Interrupt, Restart and Stop kernel, the reason a kernel stopped with "Start
  kernel" or "Restart kernel", and a reconnect that reads the stored outputs first and shows each output once.
- Added: Python cell outputs on the notebook page show tables (the first 1,000 rows with "Showing 1,000 of N
  rows"), PNG images and Markdown, besides text and errors. HTML and JavaScript outputs are not run on the
  page: they say so, and point to JupyterLab.
- Added: Clear outputs on the notebook page, for one cell or all (a cell that still runs keeps its output and
  the page says so), "Download with my outputs" in the notebook's menu, and a Profile link from each SQL cell's
  result to its query.
- Added: the notebook page shows your own last outputs when it opens, without starting a kernel. An output
  from an earlier version of the cell's code is greyed with "Results from an earlier version of this cell". An
  output over the size cap says "Output too large to keep; run again to see it". A file that carries outputs
  of its own shows them only on "Show them", with a warning about who can see them, and after the page's
  first save it says that the version before keeps them.
- Added: Versions in the notebook's menu lists the kept versions, newest first, with who wrote each, when, its
  kind and size ("Outside the platform" for a write from outside). "Open" shows a version read-only with
  "Restore this version" and "Back to current". A restore writes your unsaved edits first, then makes the version
  the current one, so the previous current version stays in the list. If the notebook changed meanwhile, the page
  offers "Reload". If the version is no longer kept, the page says so.
