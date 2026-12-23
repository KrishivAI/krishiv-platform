-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- BKP-S: the backup worker writes as the cross-organization role, and says in the install's audit list how each
-- backup ended and which it removed. That role inserts these actions there and no other.
SET lock_timeout = '5s';

GRANT INSERT (at, id, source, action, object_kind, object_id, outcome, reason_class, details)
    ON install_audit_records TO krishiv_platform_xorg;
CREATE POLICY backup_worker_insert ON install_audit_records FOR INSERT TO krishiv_platform_xorg
    WITH CHECK (source = 'platform' AND action IN ('backup.expire', 'backup.finish', 'backup.restore'));
