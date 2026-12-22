- Added: governed tags, at `/api/v1/w/{ws}/tags`. A tag has a key, an optional list of values it takes, and an owner; it is put
  on catalogs, schemas, tables and other objects, or on a column, and `READ` on the tag (or on one of its values,
  `tag/{tag}={value}`) reads every object that carries it. A tag on a column gives nothing on the table.
  `access:explain` names the tag, and the grants of an object list what its tags give.
- Changed: grants, `shared` and `access:explain` take catalogs, schemas, tables and the other catalog objects, where they
  answered `404` for them before.
