- Internal: the store's audit record writer (`records::audit::write_record`), which writes one record in the
  action's own transaction; a changed secret is recorded as changed, never with its value. No route calls it yet.
