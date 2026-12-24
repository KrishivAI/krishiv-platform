- Fixed: a job's SQL task waits for a compute whose start is still in the queue of starts. Its first attempts used to
  end as lost at once.
