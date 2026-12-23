- Added: any member of a workspace finds people, teams and service principals to share with at
  `GET /api/v1/w/{ws}/principals?q=`: at most 20 active members, by the start of a name or address. A workspace admin
  searches the whole organization with `scope=organization`. A principal has 120 searches a minute.
