- Changed: a new member of a `sql` compute starts with the engine's result cache on (`krishiv.resultCache.enabled`),
  one of any other profile with it off. A session can still set it. The engine decides which queries it keeps.
