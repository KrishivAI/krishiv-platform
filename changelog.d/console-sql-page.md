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
- Added: a saved query with parameters runs and is scheduled with their values: a field for each over the editor, filled
  with its default.
- Fixed: a saved query that you may only read says so and offers "Copy to edit", where edits could not be saved before.
- Fixed: closing the page right after an edit was undone asks first while the edit may still be saved; a late answer of
  History no longer replaces the result of a newer run; a query's copy no longer shows the job of the first one.
- Fixed: a script (`BEGIN … END`) after another statement is scheduled whole. "Edit comment" chosen twice keeps the text.
  Rows of a table's Data tab that are no longer kept are read again by a new run.
- Fixed: a time without seconds or with a space for the `T` is taken as a parameter's value, "Copy to edit" starts with
  that query's own defaults, and a copy made after a conflict keeps the values given to it. A query that you may only
  read links to its job.
- Fixed: when another person signs in after a session ended, the text and values typed before are gone. A saved edit is
  the text a dashboard uses at once. "Copy to edit" adds a query whose text is only a part of yours, and does not take
  over the schedule of the query before. A query that you may only read offers the line of a division by zero, not a
  correction. A statement without rows says its cost again.
- Fixed: when another person signs in in another tab, or after the console could not learn who is signed in, the open
  page starts afresh with nothing of the last one. A late answer of a save does not put an older text back, and a job
  made for the new query stays with that query when another one takes its place.
- Fixed: the open queries and the schedules a browser remembers are kept for each person, so the next one to sign in
  there does not see them. A query that later gets the name of another one takes neither its schedule nor its values, and
  a whole number that does not fit in 64 bits is asked for again.
- Fixed: a save or a schedule that is still on its way sends nothing more once another person has signed in in another
  tab. A schedule answered late stays with the query it was asked for, also when another query has its name by then or
  the page was left and opened again, and a browser that stores nothing no longer forgets the schedule before. A text of
  History opens alone in a new query that nobody typed in, and History stays when a later check of who is signed in fails.
- Fixed: a waiting edit, and a text opened from Queries or History, no longer reach the person who signed in in another
  tab. A late answer of a save does not take the place of a later query with the same name. The field of a variant
  (`` `v`:amount ``) is not asked for as a value, "Now" in a table's History stands at the version the table really has
  now, and a value's name stays beside its field.
- Fixed: a query no longer runs for the person who signed in in another tab. "Leave without saving" also drops an edit
  that was about to be sent. Changes to a query that a project manages can be saved as a copy. "Run again" shows the
  text it opened, not the query that was open last. A value after a hint (`/*+ … */ :amount`) is bound, and a schedule
  answered late stays with a query that was opened again and saved meanwhile.
- Fixed: a run, a save, a schedule or a copy that is cancelled before it was sent is not sent any more. The browser also
  asks before it drops an unsaved new query while another page shows. A value is asked for after a word of SQL
  (`LIMIT :amount`) and not for the field of a variant written with a space (`v :amount`). After a sign-out the console
  really asks who is signed in, and the sessions and tokens of the person before are not shown to the next one. In a
  table's Data, Cancel no longer reaches for the run before.
- Fixed: signing out asks about unsaved work first, while you are still signed in. After that nothing holds the page, so
  nothing of it, a new token's secret for example, stays for the next person. Cancel and Escape in the windows of Save
  and Schedule hold from the moment they are pressed.
- Fixed: Schedule makes its job in the workspace its window was opened in, also when another workspace has the name by
  then, and it shows only to a person who may create jobs.
- Fixed: signing out from a dashboard or pipeline with unsaved changes asks once, before the session ends, and nothing on
  the page can be changed while the server answers. The link to a scheduled query's job opens it in its own workspace,
  also when another one has the name by then.
- Fixed: a query is saved in the workspace its Save window was opened in, also when another one has the name by then. A
  session that ends while a change to a saved query waits to be saved says so once, and sign-in can be reached.
