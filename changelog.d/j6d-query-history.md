- Added: `platformd serve` serves the query history, `GET /api/v1/w/{workspace}/queries` and
  `GET /api/v1/w/{workspace}/queries/{query_id}?compute=&session=`: a workspace admin sees every query, others
  their own. A query that a console or MCP statement ran names that statement (`statement_id`), so
  `POST /statements/{statement}:cancel` can cancel it.
- Added: the end of a console or MCP statement writes its query's history row (state, error class, principal,
  compute, times, `source` `sql_editor` or `agent`).
- Changed: the query records' `source` filter takes the console's words (`sql_editor`, `notebook`, `job_run`,
  `bi_tool`, `agent`, `other`).
- Upgrade: migration `20261209150000_records_statement_history` lets the cross-organization role
  (`krishiv_platform_xorg`) insert into `query_live` (named columns only) and adds the index
  `console_statements_query`; it runs with the others at start and needs nothing from you.
