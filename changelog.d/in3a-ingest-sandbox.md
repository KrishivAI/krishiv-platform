- Internal: the sandbox manager can make a sandbox for a task that reads an outside source (its hosts only, no compute,
  no endpoint of the cell, no platform token) and for a task that sends its work to its compute (the named endpoints
  and the package hosts an admin listed, none by default). `dbt` tasks ask for the second; nothing asks for the first yet.
