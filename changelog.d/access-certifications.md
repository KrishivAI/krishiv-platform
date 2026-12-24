- Added: certification of tables, views, materialized views and streaming tables: a person who reads the object and
  holds `WRITE` on the reserved tag `krishiv.certification` marks it certified or deprecated with
  `PUT /api/v1/w/{workspace}/objects/{type}/{id}/certification`, takes the mark off with `DELETE`, and
  `GET /api/v1/w/{workspace}/certifications` lists the marks. A later change of the columns, the owner or a view's
  definition sets `changed_since`.
- Changed: governed tag keys that start with `krishiv.` are reserved and refused.
- Upgrade: a migration adds the `certifications` table and two triggers; nothing to do.
