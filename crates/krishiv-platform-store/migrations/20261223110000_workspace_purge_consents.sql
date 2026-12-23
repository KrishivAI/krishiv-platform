-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The workspace purge (tenancy.md section 6) deletes a deleted workspace's consents, and finds them by workspace.
SET lock_timeout = '5s';
GRANT SELECT (workspace_id) ON oauth_consents TO krishiv_platform_xorg;
