- Added: `platformd serve` serves the program-internal Unix socket when `KRISHIV_LISTEN_PROGRAMS` names its path
  (its directory must give others no access; the socket is `0660`). Only `platformd`'s own user is a program there,
  as the `platform-mcp` role. It mounts the MCP statement route (`POST /internal/v1/mcp/statements`) over the
  store: the live `mcp_token_ids` row, the compute the address names (by id or name), and one `mcp_statement.run`
  workspace audit record per statement (`allowed` with `details.state` `finished` or `cancelled`, `denied` or
  `failed` with the error class). It stays fail closed: the `RUN` check refuses every caller until the access
  checker lands, and no statement runs until a read-only engine session can be opened
  (`KRISHIV_MCP_READ_ONLY_UNAVAILABLE`, naming the compute). A person or service principal is matched by its
  prefixed id and kind only. The socket drains with the public listener; its file is removed when the stop arrives, before the drain.
