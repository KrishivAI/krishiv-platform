- Internal: the store has a task queue with a housekeeping loop, an outbox with a relay that stamps positions, and
  `LISTEN` wake-ups; the pgTAP row-security suite walls the outbox as the first positioned table.
