- Changed: the SQL page of the console has tables, saved queries and notebooks on the left, and Save, Schedule and Run
  in sight. On a phone the result is on the screen with the query.
- Added: Save keeps a query under a name in the workspace, and Schedule makes a job from it in one window that shows the
  next times it runs. It asks what each run does with the rows: replace a table, add to a table, or only check them.
- Added: a failed statement says what went wrong with its line marked, and a division by zero is corrected with one
  button, "Use try_divide".
- Changed: with one compute to use, SQL and notebooks run on it and do not ask which. Its name and state stay visible.
- Fixed: on a server that does not take files from the editor, the console asks before a refresh or close would lose a
  query's text.
- Added: on a phone, "Choose the compute" in the menu with three dots shows the choice of compute again after a run.
- Fixed: a query saved or scheduled goes to the workspace it was written in, with the text shown when it was sent, also
  when another query or workspace is opened meanwhile.
- Fixed: "Read again" on a table's Data tab asks before it starts a compute that has stopped, and a run whose state
  cannot be read no longer keeps the tab waiting.
- Fixed: a query saved as a copy after a conflict keeps its parameters, compute and description, and a save tried again
  after a lost answer makes no second query.
- Fixed: History finds the queries typed in the editor also when jobs or agents ran many, and a failed or cancelled one
  offers its text. A download is named after the query its rows came from.
