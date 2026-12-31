- Internal: a binary built on `platformd` can link in plug-ins (`platformd::ext::Plugin`). A plug-in adds public routes,
  tables with their own migrations, housekeeping work, audit actions and product events; `platformd migrate`, `restore`
  and the removal of a deleted workspace take its tables in. The open build has no plug-in and behaves as before.
- Internal: `platformd migrate` and the start refuse a plug-in whose migrations are not all applied, or whose tables are not
  under the tenancy policies, and a restore stops when the backup has rows of a plug-in the program does not have
  (`--empty-plugins` goes on without them).
