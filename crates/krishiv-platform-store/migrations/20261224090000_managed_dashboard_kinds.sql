-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A project can own saved queries, dashboards and alerts too.
SET lock_timeout = '5s';

ALTER TABLE managed_objects
    DROP CONSTRAINT managed_objects_object_kind_check,
    ADD CONSTRAINT managed_objects_object_kind_check CHECK (
        object_kind IN (
            'schema', 'table', 'compute', 'secret', 'job',
            'saved_query', 'dashboard', 'alert'
        )
    );
