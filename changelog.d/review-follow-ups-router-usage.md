- Fixed: `from` and `to` of the usage and the query history API are exact below a microsecond: a record just before
  `from` is no longer counted, and one just before `to` no longer left out.
- Fixed: the router's table file keeps the time the table was last known fresh: a blank line on the stream, or a failed
  write tried again, no longer gives it a later time.
