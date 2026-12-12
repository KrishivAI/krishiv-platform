- Fixed: a retention delete step and a legal hold placed while it runs take turns, so no record is deleted under a hold
  committed during the step.
- Fixed: a retention or legal-hold change whose audit record is refused is undone, so no commit keeps it without its
  record; a lift and a placement of the same hold take turns.
- Fixed: the relay's position stamping bounds each wait on a record row's lock by its idle limit; a stamp that waits
  longer fails its pass, which the next turn retries.
