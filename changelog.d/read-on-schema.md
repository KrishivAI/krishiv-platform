- Fixed: `READ` can be granted on a schema or a catalog, as the documentation says; the server answered `400`. It
  covers every table, view, volume and secret in it, also those added later, and nothing in another schema. The Share
  dialog has the level "Can view" for a schema and a catalog.
