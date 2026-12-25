- Fixed: listing catalogs, schemas or objects finds everything you can see, behind any number of items you cannot see,
  and no page comes back empty with a token for the next one. A page token from before the upgrade may say that it is no
  longer valid: start the list again.
- Fixed: an agent's list, in the catalog browser and in the Iceberg catalog, no longer ends early when the agent owns many
  items it cannot see.
