- Security: the cross-organization role reads every organization only with no holder set and then writes nothing;
  with a holder set it reads and writes only that holder's rows. Its write grants are named per table: `DELETE`
  on a workspace table by default, any other one listed in the table's migration.
