- Added: a job can have a `for_each` task, set through the API, which runs one `sql` or `run_job` task once for each
  item of a list, up to a given number at once. The item is the parameter `item`. The task ends after the last item,
  and fails when an item failed or when the list is not a list of at most 1,000 strings.
