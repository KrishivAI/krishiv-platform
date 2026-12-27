- Fixed: `platformd serve` runs the outbox relay. Without it no event or record got its position, so housekeeping
  could not remove old events and the `outbox` table only grew. Events already waiting get their positions after the
  upgrade and those older than an hour are then removed.
