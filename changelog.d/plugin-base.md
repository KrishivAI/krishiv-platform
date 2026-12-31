- Internal: a binary built on `platformd` can link in plug-ins (`platformd::ext::Plugin`). A plug-in adds public routes,
  tables with their own migrations, housekeeping work, audit actions and product events; `platformd migrate`, `restore`
  and the removal of a deleted workspace take its tables in. The open build has no plug-in and behaves as before.
