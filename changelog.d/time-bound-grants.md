- Added: a grant in a workspace can have an end: `POST /api/v1/w/{ws}/grants` takes `expires_at`. From that time on new
  requests are refused and the grant is no longer listed; a `MANAGE` grant cannot have an end
  (`KRISHIV_GRANT_EXPIRY_ON_MANAGE`).
- Internal: a background job removes ended grants every minute, with a `grant.expire` audit record and a
  `grant.revoked` event.
- Upgrade: migration `20261218140000_grants_expires_at` adds a column, an index and row policies to `grants` and holds a
  short lock on that table (5 s lock timeout); existing grants keep having no end, and there is nothing to do.
