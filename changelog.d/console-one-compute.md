- Changed: with only one compute that you may use, the console's job form and dashboard settings use it and show no list
  to choose from. While that compute waits for a person to start it, when it is a registered server or its engine is
  before 0.4.0, a job may also run elsewhere. A saved job or dashboard that runs elsewhere stays there until you move it.
- Changed: the console offers no registered server as a dashboard's compute, because its panels cannot run there.
- Changed: the console's lists of computes to choose from leave out the computes made for a job run or a pipeline.
- Added: the console's Computes page says when a second compute helps, while there is only one.
- Fixed: the console's Stop and Delete windows for a compute say that running queries are ended after a short time, that
  open results are lost (for a registered server: that it goes on), and that the name `default` cannot be used again.
