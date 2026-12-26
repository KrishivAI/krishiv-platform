-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Who a team stands for, and who is a member of a workspace: the one answer that the access decision, run-as, the
-- sign-in over MCP and the people picker all read.
--
-- Both run with the caller's rights, so row-level security limits them to the organization (and the workspace) of the
-- caller's transaction. Both have the fixed `search_path` that the catalog check asks of every function. The planner
-- does not fold such a function into the statement that calls it, so each call is a query of its own, by index.
SET lock_timeout = '5s';

-- The teams that `p_principal` acts through: those it is in that are active. A deactivated team gives nothing, and an
-- agent has nothing through a team.
CREATE FUNCTION active_teams_of(p_principal uuid)
RETURNS TABLE (team_id uuid)
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT t.team_id
    FROM public.team_members t
    JOIN public.principals me ON me.org_id = t.org_id AND me.id = t.principal_id
    JOIN public.principals team ON team.org_id = t.org_id AND team.id = t.team_id
    WHERE t.principal_id = p_principal AND me.kind <> 'agent' AND team.state = 'active'
$fn$;
REVOKE EXECUTE ON FUNCTION active_teams_of(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION active_teams_of(uuid) TO krishiv_platform_app;

-- The members of `p_workspace` that make `p_principal` one: itself, and its active teams. No row: not a member. A row
-- of its own is what a person's own roles need; any row gives `USE` on the workspace.
CREATE FUNCTION workspace_memberships_of(p_workspace uuid, p_principal uuid)
RETURNS TABLE (member_id uuid)
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT m.principal_id
    FROM public.workspace_members m
    WHERE m.workspace_id = p_workspace
      AND (m.principal_id = p_principal
           OR m.principal_id IN (SELECT t.team_id FROM public.active_teams_of(p_principal) t))
$fn$;
REVOKE EXECUTE ON FUNCTION workspace_memberships_of(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION workspace_memberships_of(uuid, uuid) TO krishiv_platform_app;
