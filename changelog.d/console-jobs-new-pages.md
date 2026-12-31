- Changed: console, Jobs: one row for each job with how its last run went, its last ten runs as small bars and its next
  run; a search by name and "Only mine". Pipelines, Schedule and Projects are in the menu beside "New".
- Changed: console, a job's page: what broke the last run, the steps with how each went, and the runs as bars and as a
  list, with the other jobs at the left and the job's settings at the right (under the page on a phone). "Steps in
  detail" and "Versions and definition" open from the settings.
- Changed: console, a run's page is named by its time. A failed run says first what broke and in which step, with "Change
  this step", which opens the job at the statement that failed, and "Repair" beside it (at the bottom of the screen on a
  phone); a run that went well has "Run again", with the same values for the parameters the job still has. The steps
  are one list, and a step's attempts, with the error class of the earlier ones, and its log open under it. The job's
  other runs are at the left, what the run ran with at the right.
- Changed: console, "Repair" shows every step of the job: which run again, which run after them and which stay as they
  are.
- Added: console, "New" on Jobs asks what should run. A query is typed and scheduled in one window and saved as a job;
  several steps have a page of their own, and a person who may make pipelines finds them there too.
- Changed: console, a job is changed on one page: its steps as a picture, and beside them the fields of the chosen step
  or the job's settings. "If it fails" and "Stop it after" are lists of the usual answers, with "Other…" for the rest.
  On a phone a step is a page of its own. A problem leads to its field, in the step or the settings that have it.
- Changed: console, a new job starts with a schedule (every day at 02:00, in the person's time zone); "Only run it by
  hand" takes it away.
- Added: console, leaving a new or changed job that is not saved asks first.
- Changed: console, a step's "Runs after" offers only steps that do not wait for it themselves.
- Fixed: console, Run now and Run again pressed once more after an answer that did not come start one run, not two.
- Fixed: console, a job that a file or another job starts says so, and times of jobs and runs are in the profile's time
  zone.
- Added: API, a job says how its latest ended run went, `last_result`: the run that ended last, which need not be the
  one queued last. The console marks a job as failing by it, and reads the list again while a run is under way.
