- Internal: the sandbox manager: it takes the requests for a sandbox, starts and stops them, and cleans up what a
  stopped manager left. No backend is wired yet: nothing a user can run changes.
- Upgrade: a migration adds the empty tables of the sandboxes; it changes no existing table.
