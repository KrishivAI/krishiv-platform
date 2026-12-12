- Added: `GET /api/v1/me` (also to a session that must still add its second step) and `PATCH /api/v1/me` are served:
  your theme, name and time zone, under `If-Match`. A service principal's name is an organization admin's to change
  (`403` `KRISHIV_NAME_ADMIN_ONLY`). The audit record `me.update` names the fields changed.
