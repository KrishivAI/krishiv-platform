-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Row security of every tenant table, in pgTAP (security CI for 0.1). `tests/pgtap.rs` loads this file into a
-- fresh migrated database as the superuser, then runs `tap.runtests('tap_tests')`: each `test_*` function runs
-- after `setup_fixture()`, and both are rolled back after it.
--
-- The superuser holds the fixture and the assertions; every probe of the wall runs as a real role of the store
-- (`tap_tests.probe`), in a block that always ends in an error, so the probe's writes and its settings never
-- outlive it. The Rust suite (`tests/tenancy.rs`) checks the same wall through the store's own entry points.
--
-- A new tenant table is a row of `tap_tests.tenant_tables()` (the guard test fails until it is).
--
-- `probe(.., NULL, NULL, ..)` is a *cleared* setting, not a fresh connection's: once one probe of the session has set
-- `krishiv.org_id`, the placeholder exists and reads `''` after the rollback. The fresh-connection case is the Rust
-- test `no_setting_sees_and_writes_nothing_on_a_fresh_and_a_reused_connection`.
--
-- A row of `tenant_tables()` has exactly the two policies `tenancy` and `cross_org` (and the migration owner's
-- select-only `owner_read` on the seven tables the partition drops read, AU-T8, on `computes` for
-- `org_running_vcpus()` and on `compute_report_tokens` for `compute_report_token_find()`; on `query_history` the owner's
-- `owner_select`, `owner_delete` and `owner_insert` for `query_history_rewrite()`, AU-T2, each with tenancy's own
-- expression; on `query_live` the owner's `owner_select` for `query_history_end()`, on `usage_late_records` its
-- `owner_insert` for the trigger on `query_history` and on `query_diagnoses_due` its `owner_insert` for both
-- functions' queue, the same expression; on `grants` the application role's restrictive `unexpired` and the
-- owner's `owner_select` and `owner_delete`, which reach lapsed rows only, for `grants_lapse()` and the two
-- triggers, ID1-e), and the position role reads
-- nothing, unless it is `positioned` (`position_apply`, the testkit's `POSITIONED`): then it also has the position
-- role's `position_read` and `position_stamp`, the application role inserts content columns only and updates or
-- deletes nothing, and the position role reads the positions of every organization (never the content) and stamps
-- an unstamped row.

CREATE SCHEMA tap_tests;

-- The fixture's ids: organizations `a` and `b`; workspaces `wa` and `wa2` of `a`, `wb` of `b`; `fresh`, an
-- organization id no row has; the person `pa` and the teams `ta` (with `pa` as member) and `ua` (no members) of `a`,
-- `pb`, `tb` and `ub` of `b` (SH1-1). A row's insert in `tenant_tables()` names `pa`, `ta` and `ua` by their literal ids (the probed role cannot call `tap_tests.id`).
CREATE FUNCTION tap_tests.id(name text) RETURNS uuid LANGUAGE sql IMMUTABLE AS $fn$
    SELECT CASE name
        WHEN 'a' THEN '00000000-0000-4000-8000-00000000000a'
        WHEN 'b' THEN '00000000-0000-4000-8000-00000000000b'
        WHEN 'wa' THEN '00000000-0000-4000-8000-0000000000a1'
        WHEN 'wa2' THEN '00000000-0000-4000-8000-0000000000a2'
        WHEN 'wb' THEN '00000000-0000-4000-8000-0000000000b1'
        WHEN 'fresh' THEN '00000000-0000-4000-8000-0000000000ff'
        WHEN 'pa' THEN '00000000-0000-4000-8000-0000000000c1'
        WHEN 'ta' THEN '00000000-0000-4000-8000-0000000000c2'
        WHEN 'pb' THEN '00000000-0000-4000-8000-0000000000d1'
        WHEN 'tb' THEN '00000000-0000-4000-8000-0000000000d2'
        WHEN 'ua' THEN '00000000-0000-4000-8000-0000000000c3'
        WHEN 'ub' THEN '00000000-0000-4000-8000-0000000000d3'
        WHEN 'qa' THEN '00000000-0000-4000-8000-0000000000c4'
        WHEN 'qb' THEN '00000000-0000-4000-8000-0000000000d4'
        WHEN 'ga' THEN '00000000-0000-4000-8000-0000000000c5'
        WHEN 'gb' THEN '00000000-0000-4000-8000-0000000000d5'
        -- The computes' rows (CM-T1), one per workspace `w`: `cm_<w>` a compute, `mb_<w>` its member.
        -- The catalog's rows (CT-T1), one set per workspace `w`: `ca_<w>` a catalog, `sc_<w>` a schema in it,
        -- `tb_<w>`, `vw_<w>`, `fn_<w>` a table, a view and a function with their kind rows, and `tbs_<w>`,
        -- `vws_<w>`, `fns_<w>` one object of each kind with no kind row yet (the own insert's); `vwl_<w>` a view with
        -- no lineage state (LI-1e); `mv_<w>`, `mvs_<w>`
        -- the same for a metric view; `vo_<w>`, `vos_<w>`
        -- the same for a volume (CT-T5), and `fl_<w>` a file in `vo_<w>`.
        -- The secrets' store's rows: `se_<w>` a secret with its kind row and version 1, `ses_<w>` a secret object
        -- with no kind row yet (the own insert's).
        -- The project deployments' rows: `pj_<w>` a project, `tn_<w>` its shared target name, `pt_<w>` the target
        -- and `pd_<w>` its deployment.
        -- The jobs module: `job_<w>` a job, `jobv_<w>` its version, `run_<w>` a run.
        -- The branches' rows (C2): `br_<w>` a branch holding `tb_<w>`, and
        -- `brs_<w>` a branch with no table yet (the own insert's). `al_<w>` is its allowlist (RT-T3).
        -- The pipelines module: `pl_<w>` a pipeline, `plv_<w>` its version, `upd_<w>` its run.
        -- A stream of changes of that pipeline: `st_<w>`.
        -- The Git copies' rows: `gc_<w>` a copy and `go_<w>` its operation, done, so the own insert's can be live.
        -- The result shares: `rs_<w>` a share.
        ELSE (SELECT format('00000000-0000-4000-8000-%s', lpad(k.n || w.n, 12, '0'))
              FROM (VALUES ('ca', '1'), ('sc', '2'), ('tb', '3'), ('tbs', '4'), ('vw', '5'), ('vws', '6'), ('vwl', '99'),
                           ('fn', '7'), ('fns', '8'), ('cm', '9'), ('mb', 'a'),
                           ('vo', 'b'), ('vos', 'c'), ('fl', 'd'), ('pj', 'e'), ('tn', 'f'),
                           ('pt', '10'), ('pd', '11'),
                           ('job', '12'), ('jobv', '13'), ('run', '14'), ('se', '15'), ('ses', '16'),
                           ('br', '17'), ('brs', '18'), ('mv', '19'), ('mvs', '1a'),
                           ('pl', '1b'), ('plv', '1c'), ('upd', '1d'), ('gc', '1e'), ('go', '1f'),
                           ('rs', '20'), ('al', '21'), ('st', '22')) AS k (p, n),
                   (VALUES ('wa', 'a1'), ('wa2', 'a2'), ('wb', 'b1')) AS w (p, n)
              WHERE name = k.p || '_' || w.p)
    END::uuid
$fn$;

-- The tenant tables, kept by hand so a table that loses its row security is still tested (and fails): its tenancy
-- column, its kind (`tenancy_apply`'s), an insert of one row with `{org}` and `{ws}` for the tenancy columns, an
-- assignment of a constant to a writable column, and whether the own-insert's organization is `fresh` (a table
-- whose tenancy column is its key) or `a`, and for a table other fixture rows reference with no cascade, a filter
-- (`xorg_delete`) naming the holder's rows nothing references, which the cross-organization role's delete under a
-- holder takes (`NULL`: the whole table): the probe counts the rows deleted, so a policy that admitted another
-- organization's rows would delete more; and whether the relay stamps it (`positioned`), with a content column the
-- position role must not read (`content`, a positioned table's; its `set_clause` assigns content too). In the order
-- a child follows its parent. A row's insert names a parent of `wa` by its literal id (the probed role cannot call
-- `tap_tests.id`).
CREATE FUNCTION tap_tests.tenant_tables()
RETURNS TABLE (tbl text, col text, kind text, insert_row text, set_clause text, fresh_org boolean,
               xorg_delete text, positioned boolean, content text)
LANGUAGE sql IMMUTABLE AS $fn$
    VALUES
        ('organizations', 'id', 'organization',
         'INSERT INTO organizations (id, name, name_key) VALUES ({org}, ''x'', ''x'')', 'name = ''renamed''', true,
         NULL, false, NULL),
        ('workspaces', 'org_id', 'organization',
         'INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) '
         'VALUES ({org}, gen_random_uuid(), ''x'', ''x'', ''spare'', ''local'')', 'name = ''renamed''', false,
         'name = ''lone''', false, NULL),
        ('workspace_old_names', 'org_id', 'organization',
         'INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) '
         'VALUES ({org}, ''00000000-0000-4000-8000-0000000000a1'', ''x'', now())', 'until = now()',
         false, NULL, false, NULL),
        ('catalogs', 'org_id', 'workspace',
         'INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', ''managed'', gen_random_uuid(), gen_random_uuid())',
         'comment = ''renamed''', false, 'name = ''lone''', false, NULL),
        ('schemas', 'org_id', 'workspace',
         'INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000001a1'', ''x'', ''x'', '
         'gen_random_uuid(), gen_random_uuid())', 'comment = ''renamed''', false, 'name = ''lone''', false, NULL),
        ('objects', 'org_id', 'workspace',
         'INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, '
         'created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000002a1'', ''table'', '
         '''relation'', ''x'', ''x'', gen_random_uuid(), gen_random_uuid())', 'comment = ''renamed''',
         false, NULL, false, NULL),
        ('tables', 'org_id', 'workspace',
         'INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000004a1'', ''iceberg'', ''s3://x/t'', true, '
         'gen_random_uuid())', 'reconciling = true', false, NULL, false, NULL),
        ('secrets', 'org_id', 'workspace',
         'INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000016a1'', ''generic'', 1, gen_random_uuid())',
         'rotated_at = now()', false, NULL, false, NULL),
        ('org_keys', 'org_id', 'organization',
         'INSERT INTO org_keys (org_id, version, state, root_key_ref, wrapped, retiring_at) '
         'VALUES ({org}, 2 + floor(random() * 1000000)::int, ''retiring'', ''file:rk_t'', decode(repeat(''00'', 28), ''hex''), now())',
         'wraps = 1', false, 'version <> 1', false, NULL),
        ('secret_versions', 'org_id', 'workspace',
         'INSERT INTO secret_versions (org_id, workspace_id, secret_id, version, kind, org_key_version, dk_nonce, dk, '
         'value_nonce, ct, created_by) VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000015a1'', '
         '2 + floor(random() * 1000000)::bigint, ''generic'', 1, decode(repeat(''00'', 12), ''hex''), '
         'decode(repeat(''00'', 48), ''hex''), decode(repeat(''00'', 12), ''hex''), decode(repeat(''00'', 17), ''hex''), '
         'gen_random_uuid())', 'created_at = now()', false, NULL, false, NULL),
        ('views', 'org_id', 'workspace',
         'INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000006a1'', ''{"spark": "SELECT 1"}'', '
         'gen_random_uuid())', 'security = ''invoker''', false, NULL, false, NULL),
        ('metric_views', 'org_id', 'workspace',
         'INSERT INTO metric_views (org_id, workspace_id, object_id, yaml, spec_version, source_type, source_text, '
         'resolved_in, parse_options, fields, schema_json, created_by_statement, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001aa1'', ''x'', ''0.1'', ''sql'', ''SELECT 1'', '
         '''{}'', ''{}'', ''{"dimensions": [], "measures": []}'', ''{}'', gen_random_uuid(), gen_random_uuid())',
         'yaml = ''renamed''', false, NULL, false, NULL),
        ('functions', 'org_id', 'workspace',
         'INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000008a1'', ''sql'', ''{}'', ''1'', '
         'gen_random_uuid())', 'security = ''invoker''', false, NULL, false, NULL),
        ('connections', 'org_id', 'workspace',
         'INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, database_identity, '
         'created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', ''postgres'', '
         '''00000000-0000-4000-8000-0000000000c1'', ''db:5432/x'', gen_random_uuid())',
         'updated_at = now()', false, 'name = ''spare''', false, NULL),
        ('cdc_slots', 'org_id', 'workspace',
         'INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000a1'', ''x'', ''watched'', '
         '''active'', gen_random_uuid())',
         'updated_at = now()', false, NULL, false, NULL),
        ('storage_credentials', 'org_id', 'workspace',
         'INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, '
         'created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', ''aws'', ''{}'', '
         '''00000000-0000-4000-8000-0000000000c1'', gen_random_uuid())',
         'updated_at = now()', false, 'name = ''spare''', false, NULL),
        ('external_locations', 'org_id', 'workspace',
         'INSERT INTO external_locations (org_id, workspace_id, id, name, name_key, url, credential_id, owner_id, '
         'created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', ''s3://x/x'', '
         '''00000000-0000-4000-8000-0000000000a1'', ''00000000-0000-4000-8000-0000000000c1'', gen_random_uuid())',
         'updated_at = now()', false, NULL, false, NULL),
        ('volumes', 'org_id', 'workspace',
         'INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000000ca1'', ''managed'', ''s3://x/v'', '
         'gen_random_uuid())', 'versions = true', false, NULL, false, NULL),
        ('volume_files', 'org_id', 'workspace',
         'INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000000ba1'', ''x'', '
         'gen_random_uuid())', 'keeper_made = true', false, NULL, false, NULL),
        ('file_write_handles', 'org_id', 'workspace',
         'INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, if_version, staging_key, '
         'expires_at, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''00000000-0000-4000-8000-000000000da1'', gen_random_uuid(), gen_random_uuid(), ''x'', now(), '
         'gen_random_uuid())', 'replace_head = true', false, NULL, false, NULL),
        ('file_versions', 'org_id', 'workspace',
         'INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000000da1'', 2, ''outside'', true, '
         '''copied'', ''x'')', 'checksum = ''renamed''', false, NULL, false, NULL),
        ('commit_log', 'org_id', 'workspace',
         'INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), 1, ''x'', gen_random_uuid())', 'support_id = ''renamed''',
         false, NULL, false, NULL),
        ('table_commit_stats', 'org_id', 'workspace',
         'INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version) '
         'VALUES ({org}, {ws}, gen_random_uuid(), 1, 1, 2)', 'operation = ''renamed''',
         false, NULL, false, NULL),
        ('table_scan_stats', 'org_id', 'workspace',
         'INSERT INTO table_scan_stats (org_id, workspace_id, table_id, day, scans) '
         'VALUES ({org}, {ws}, gen_random_uuid(), current_date, 1)', 'scans = 2',
         false, NULL, false, NULL),
        ('table_quality_state', 'org_id', 'workspace',
         'INSERT INTO table_quality_state (org_id, workspace_id, table_id, muted_at) '
         'VALUES ({org}, {ws}, gen_random_uuid(), now())', 'muted_at = now()',
         false, NULL, false, NULL),
        ('maintenance_runs', 'org_id', 'workspace',
         'INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) '
         'VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''expiry'', now())', 'error_class = ''renamed''',
         false, NULL, false, NULL),
        ('table_loads', 'org_id', 'workspace',
         'INSERT INTO table_loads (org_id, workspace_id, table_id, first_at, last_at, commits) '
         'VALUES ({org}, {ws}, gen_random_uuid(), now(), now(), 1)', 'commits = 2',
         false, NULL, false, NULL),
        ('refused_commits', 'org_id', 'workspace',
         'INSERT INTO refused_commits (org_id, workspace_id, table_id, metadata_location, reason) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''dismissed'')', 'reason = ''renamed''',
         false, NULL, false, NULL),
        ('branches', 'org_id', 'workspace',
         'INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''probe'', ''probe'', ''workspace'', gen_random_uuid(), '
         'now() + interval ''1 day'')', 'name = ''renamed''', false, NULL, false, NULL),
        ('branch_tables', 'org_id', 'workspace',
         'INSERT INTO branch_tables (org_id, workspace_id, branch_id, table_id, base_metadata_location) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000018a1'', ''00000000-0000-4000-8000-0000000003a1'', '
         '''x'')', 'base_resolved = true', false, NULL, false, NULL),
        ('schema_byte_deltas', 'org_id', 'workspace',
         'INSERT INTO schema_byte_deltas (org_id, workspace_id, id, schema_id, bytes, source) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000002a1'', 1, ''commit'')',
         'bytes = 0', false, NULL, false, NULL),
        ('quotas', 'org_id', 'workspace',
         'INSERT INTO quotas (org_id, workspace_id, id, quota, limit_value, unit) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''other'', 1, ''bytes'')',
         'limit_value = 2', false, NULL, false, NULL),
        ('quota_usage', 'org_id', 'workspace',
         'INSERT INTO quota_usage (org_id, workspace_id, quota, holder_id, in_use, state) '
         'VALUES ({org}, {ws}, ''personal_storage'', gen_random_uuid(), 1, ''ok'')',
         'in_use = 2', false, NULL, false, NULL),
        ('computes', 'org_id', 'workspace',
         'INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, '
         'spark_version, owner_principal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', '
         '''zzzzzzzzzzzzzzzzzzzzzzzzzz'', ''shared'', ''small'', ''sql'', ''local'', ''4.1'', gen_random_uuid(), '
         'gen_random_uuid())', 'kind = ''job''', false, NULL, false, NULL),
        ('compute_members', 'org_id', 'workspace',
         'INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, accepts_new) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000009a1'', ''small'', ''start'', '
         'true)', 'address = ''x''', false, NULL, false, NULL),
        ('session_grants', 'org_id', 'workspace',
         'INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000000aa1'', '
         'replace(gen_random_uuid()::text, ''-'', ''''), decode(repeat(''00'', 32), ''hex''), gen_random_uuid())',
         'acting_app = ''x''', false, NULL, false, NULL),
        ('compute_intervals', 'org_id', 'workspace',
         'INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, '
         'started_at, billable, bill_reason) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', '
         'gen_random_uuid(), ''small'', now(), true, ''normal'')', 'billable = false', false, NULL, false, NULL),
        ('compute_events', 'org_id', 'workspace',
         'INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, seq, reason, message, '
         'actor, at) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', 1, ''Starting'', ''x'', '
         '''platform'', now())', 'message = ''renamed''', false, NULL, false, NULL),
        -- A wake belongs to a compute (cascading key), so the own-scope insert makes its compute too.
        ('compute_wakes', 'org_id', 'workspace',
         'WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, '
         'profile, backend, spark_version, owner_principal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''v'', ''v'', ''vvvvvvvvvvvvvvvvvvvvvvvvvv'', ''shared'', ''small'', ''sql'', ''local'', ''4.1'', '
         'gen_random_uuid(), gen_random_uuid()) RETURNING id) '
         'INSERT INTO compute_wakes (org_id, workspace_id, id, compute_id, source_addr, started) '
         'SELECT {org}, {ws}, gen_random_uuid(), id, ''192.0.2.1'', true FROM c',
         'at = now()', false, NULL, false, NULL),
        -- Auto's decisions (RT2-a1) belong to a compute (cascading key), so the own-scope insert makes its compute too.
        ('compute_auto_decisions', 'org_id', 'workspace',
         'WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, '
         'profile, backend, spark_version, owner_principal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''u'', ''u'', ''uuuuuuuuuuuuuuuuuuuuuuuuuu'', ''shared'', ''small'', ''sql'', ''local'', ''4.1'', '
         'gen_random_uuid(), gen_random_uuid()) RETURNING id) '
         'INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, '
         'to_value, reason) SELECT {org}, {ws}, gen_random_uuid(), id, now(), ''idle_timeout'', 600, 450, '
         '''idle_unused'' FROM c',
         'reason = ''install_max''', false, NULL, false, NULL),
        -- The reconcile loop's claim row (CM-T4): one per compute, so the own-scope insert makes its compute too
        -- (the cross-organization role, which may not insert a compute, is refused by that half).
        ('compute_claims', 'org_id', 'workspace',
         'WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, '
         'profile, backend, spark_version, owner_principal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''y'', ''y'', ''yyyyyyyyyyyyyyyyyyyyyyyyyy'', ''shared'', ''small'', ''sql'', ''local'', ''4.1'', '
         'gen_random_uuid(), gen_random_uuid()) RETURNING id) '
         'INSERT INTO compute_claims (org_id, workspace_id, compute_id) SELECT {org}, {ws}, id FROM c',
         'due_at = now()', false, NULL, false, NULL),
        -- The registered computes' reports: each row names the compute of `wa`. Its state row is there already.
        ('compute_report_tokens', 'org_id', 'workspace',
         'INSERT INTO compute_report_tokens (org_id, workspace_id, compute_id, id, token_hash, created_by) VALUES '
         '({org}, {ws}, ''00000000-0000-4000-8000-0000000009a1'', gen_random_uuid(), '
         'decode(repeat(''ab'', 32), ''hex''), gen_random_uuid())',
         'last_used_at = now()', false, NULL, false, NULL),
        ('compute_report_positions', 'org_id', 'workspace',
         'INSERT INTO compute_report_positions (org_id, workspace_id, compute_id, ring, segment, byte_offset) VALUES '
         '({org}, {ws}, ''00000000-0000-4000-8000-0000000009a1'', ''probe'', 0, 0)',
         'gaps = 1', false, NULL, false, NULL),
        ('compute_report_state', 'org_id', 'workspace',
         'INSERT INTO compute_report_state (org_id, workspace_id, compute_id, day, hour_started_at) VALUES '
         '({org}, {ws}, ''00000000-0000-4000-8000-0000000009a1'', current_date, now()) '
         'ON CONFLICT (org_id, workspace_id, compute_id) DO UPDATE SET rows_today = 2',
         'rows_today = 1', false, NULL, false, NULL),
        -- The pipelines module: a pipeline and its first version are made together.
        ('pipelines', 'org_id', 'workspace',
         'WITH n AS (SELECT gen_random_uuid() AS p, gen_random_uuid() AS v), v AS (INSERT INTO '
         'pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) SELECT {org}, {ws}, v,'
         ' p, 1, ''[]'', ''api'', p FROM n) INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, '
         'owner_principal, storage_uri, current_version_id, created_by) SELECT {org}, {ws}, p, ''tp1'', ''tp1'''
         ', p, ''s3://t/'' || p, v, p FROM n',
         'version = 2', false, NULL, false, NULL),
        ('pipeline_versions', 'org_id', 'workspace',
         'WITH n AS (SELECT gen_random_uuid() AS p, gen_random_uuid() AS v), p AS (INSERT INTO pipelines ('
         'org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, current_version_id, created_by) '
         'SELECT {org}, {ws}, p, ''tp2'', ''tp2'', p, ''s3://t/'' || p, v, p FROM n) INSERT INTO '
         'pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) SELECT {org}, {ws}, '
         'v, p, 1, ''[]'', ''api'', p FROM n',
         'source = ''renamed''', false, NULL, false, NULL),
        ('pipeline_files', 'org_id', 'workspace',
         'INSERT INTO pipeline_files (org_id, workspace_id, hash, bytes, size) VALUES ({org}, {ws}, sha256(''t'
         'p''), ''tp'', 2)',
         'stored_at = now()', false, NULL, false, NULL),
        ('dataset_sources', 'org_id', 'workspace',
         'INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, source_name, '
         'version) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), ''d'', ''own'', 1)',
         'source_name = ''renamed''', false, NULL, false, NULL),
        -- The claims are the organization's, so there is no {ws}: the claim is for `pl_wa2`, which has none yet.
        ('pipeline_storage_claims', 'org_id', 'organization',
         'INSERT INTO pipeline_storage_claims (org_id, storage_uri, pipeline_workspace_id, pipeline_id) '
         'VALUES ({org}, ''s3://t/own'', ''00000000-0000-4000-8000-0000000000a2'', '
         '''00000000-0000-4000-8000-000000001ba2'')',
         'claimed_at = now()', false, NULL, false, NULL),
        -- A run of `pl_wa`, whose fixture run is over; a refresh and an event of that run (`upd_wa`).
        ('updates', 'org_id', 'workspace',
         'INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, '
         'request_id) VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000001ba1'', '
         'gen_random_uuid(), ''manual'', gen_random_uuid(), gen_random_uuid())',
         'reason = ''renamed''', false, NULL, false, NULL),
        ('update_asks', 'org_id', 'workspace',
         'INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id, '
         'compute_generation) VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001ba1'', '
         '''00000000-0000-4000-8000-000000001da1'', gen_random_uuid(), 9, gen_random_uuid(), 1)',
         'outcome = ''renamed''', false, NULL, false, NULL),
        -- A pipeline has one lease at most, so the lease is made with a pipeline of its own.
        ('pipeline_leases', 'org_id', 'workspace',
         'WITH n AS (SELECT gen_random_uuid() AS p, gen_random_uuid() AS v), v AS (INSERT INTO '
         'pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) SELECT {org}, {ws}, v,'
         ' p, 1, ''[]'', ''api'', p FROM n), p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, '
         'owner_principal, storage_uri, current_version_id, created_by) SELECT {org}, {ws}, p, ''tp3'', ''tp3'''
         ', p, ''s3://t/'' || p, v, p FROM n) INSERT INTO pipeline_leases (org_id, workspace_id, pipeline_id) '
         'SELECT {org}, {ws}, p FROM n',
         'events_position = 2', false, NULL, false, NULL),
        ('table_refreshes', 'org_id', 'workspace',
         'INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, state) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001da1'', ''own'', ''queued'')',
         'reason = ''renamed''', false, NULL, false, NULL),
        ('pipeline_checks', 'org_id', 'workspace',
         'INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) '
         'VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), now())',
         'expires_at = now()', false, NULL, false, NULL),
        ('pipeline_events', 'org_id', 'workspace',
         'INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001da1'', 2, ''run.state'', ''platform'')',
         'kind = ''renamed''', false, NULL, false, NULL),
        -- A stream of `pl_wa` of its own; an event of `st_wa` and a request to sync it again.
        ('ingest_streams', 'org_id', 'workspace',
         'INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, '
         'target_table, mode, state) VALUES ({org}, {ws}, gen_random_uuid(), ''pipeline'', '
         '''00000000-0000-4000-8000-000000001ba1'', gen_random_uuid(), ''own'', ''own'', ''cdc'', ''pending'')',
         'state = ''renamed''', false, NULL, false, NULL),
        ('ingest_events', 'org_id', 'workspace',
         'INSERT INTO ingest_events (org_id, workspace_id, stream_id, seq, kind) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000022a1'', 2, ''state'')',
         'kind = ''renamed''', false, NULL, false, NULL),
        ('resync_requests', 'org_id', 'workspace',
         'INSERT INTO resync_requests (org_id, workspace_id, id, stream_id, state, reason, estimate, requested_by, '
         'expires_at) VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000022a1'', '
         '''estimated'', ''x'', ''{}'', gen_random_uuid(), now())',
         'reason = ''renamed''', false, NULL, false, NULL),
        -- A dataset of `pl_wa`; its hold and its day of use are made with a dataset of their own.
        ('pipeline_datasets', 'org_id', 'workspace',
         'INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) VALUES ({org}, {ws}, '
         'gen_random_uuid(), ''00000000-0000-4000-8000-000000001ba1'', ''own'', ''materialized_view'')',
         'last_method = ''renamed''', false, NULL, false, NULL),
        ('dataset_holds', 'org_id', 'workspace',
         'WITH d AS (INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) VALUES ({org}, '
         '{ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000001ba1'', ''held'', ''materialized_view'') '
         'RETURNING id) INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) SELECT {org}, {ws}, '
         'id, ''00000000-0000-4000-8000-000000001da1'' FROM d',
         'held_at = now()', false, NULL, false, NULL),
        ('dataset_usage_daily', 'org_id', 'workspace',
         'WITH d AS (INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) VALUES ({org}, '
         '{ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000001ba1'', ''used'', ''materialized_view'') '
         'RETURNING id) INSERT INTO dataset_usage_daily (org_id, workspace_id, dataset_id, day, reads) SELECT {org}, '
         '{ws}, id, current_date, 1 FROM d',
         'reads = 2', false, NULL, false, NULL),
        ('check_results', 'org_id', 'workspace',
         'INSERT INTO check_results (org_id, workspace_id, update_id, dataset_name, check_name, action, scope) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001da1'', ''own'', ''c'', ''warn'', ''table'')',
         'reason = ''renamed''', false, NULL, false, NULL),
        ('pipeline_triggers', 'org_id', 'workspace',
         'INSERT INTO pipeline_triggers (org_id, workspace_id, id, pipeline_id, kind, spec, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000001ba1'', ''cron'', ''{}'', '
         'gen_random_uuid())',
         'last_error = ''renamed''', false, NULL, false, NULL),
        -- A stream of `pl_wa`; its event and its request are made with a stream of their own.
        ('ingest_streams', 'org_id', 'workspace',
         'INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, '
         'target_table, mode, state) VALUES ({org}, {ws}, gen_random_uuid(), ''pipeline'', '
         '''00000000-0000-4000-8000-000000001ba1'', gen_random_uuid(), ''public.own'', ''own'', ''cdc'', '
         '''streaming'')',
         'last_error_class = ''renamed''', false, NULL, false, NULL),
        ('ingest_events', 'org_id', 'workspace',
         'WITH s AS (INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, '
         'target_table, mode, state) VALUES ({org}, {ws}, gen_random_uuid(), ''pipeline'', '
         '''00000000-0000-4000-8000-000000001ba1'', gen_random_uuid(), ''public.ev'', ''ev'', ''cdc'', '
         '''streaming'') RETURNING id) '
         'INSERT INTO ingest_events (org_id, workspace_id, stream_id, seq, kind) SELECT {org}, {ws}, id, 1, '
         '''state'' FROM s',
         'kind = ''renamed''', false, NULL, false, NULL),
        ('resync_requests', 'org_id', 'workspace',
         'WITH s AS (INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, '
         'target_table, mode, state) VALUES ({org}, {ws}, gen_random_uuid(), ''pipeline'', '
         '''00000000-0000-4000-8000-000000001ba1'', gen_random_uuid(), ''public.rq'', ''rq'', ''cdc'', '
         '''streaming'') RETURNING id) '
         'INSERT INTO resync_requests (org_id, workspace_id, id, stream_id, state, reason, estimate, requested_by, '
         'expires_at) SELECT {org}, {ws}, gen_random_uuid(), id, ''estimated'', ''r'', ''{}'', gen_random_uuid(), '
         'now() FROM s',
         'reason = ''renamed''', false, NULL, false, NULL),
        -- The jobs module: a child's own-scope insert makes its parent (job or run) too.
        ('jobs', 'org_id', 'workspace',
         'INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_principal, creat'
         'ed_by) VALUES ({org}, {ws}, gen_random_uuid(), ''tj1'', ''tj1'', gen_random_uuid(), gen_random_uuid('
         '), gen_random_uuid()) RETURNING id',
         'paused = true', false, NULL, false, NULL),
        ('job_versions', 'org_id', 'workspace',
         'WITH j AS (INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_princ'
         'ipal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''tj2'', ''tj2'', gen_random_uuid(), gen_r'
         'andom_uuid(), gen_random_uuid()) RETURNING id) INSERT INTO job_versions (org_id, workspace_id, id, j'
         'ob_id, number, definition, definition_hash, source, created_by) SELECT {org}, {ws}, gen_random_uuid('
         '), id, 1, ''{}'', decode(''00'', ''hex''), ''api'', gen_random_uuid() FROM j',
         'source = ''renamed''', false, NULL, false, NULL),
        ('job_triggers', 'org_id', 'workspace',
         'WITH j AS (INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_princ'
         'ipal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''tj3'', ''tj3'', gen_random_uuid(), gen_r'
         'andom_uuid(), gen_random_uuid()) RETURNING id) INSERT INTO job_triggers (org_id, workspace_id, id, j'
         'ob_id, kind, spec, created_by) SELECT {org}, {ws}, gen_random_uuid(), id, ''cron'', ''{}'', gen_rand'
         'om_uuid() FROM j',
         'enabled = false', false, NULL, false, NULL),
        ('runs', 'org_id', 'workspace',
         'INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, r'
         'un_as_principal) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', gen_random_uuid()'
         ', ''queued'', ''manual'', gen_random_uuid())',
         'wait_holder = ''renamed''', false, NULL, false, NULL),
        ('task_attempts', 'org_id', 'workspace',
         'WITH r AS (INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trig'
         'ger_kind, run_as_principal) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', gen_ra'
         'ndom_uuid(), ''queued'', ''manual'', gen_random_uuid()) RETURNING id) INSERT INTO task_attempts (org'
         '_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind, job_version_id) SELECT '
         '{org}, {ws}, id, ''a'', 0, 1, ''pending'', ''sql'', gen_random_uuid() FROM r',
         'executor_ref = ''renamed''', false, NULL, false, NULL),
        ('task_values', 'org_id', 'workspace',
         'WITH r AS (INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trig'
         'ger_kind, run_as_principal) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', gen_ra'
         'ndom_uuid(), ''queued'', ''manual'', gen_random_uuid()) RETURNING id) INSERT INTO task_values (org_i'
         'd, workspace_id, run_id, task_key, name, value, attempt) SELECT {org}, {ws}, id, ''a'', ''n'', ''1'','
         ' 1 FROM r',
         'value = ''2''', false, NULL, false, NULL),
        ('backfills', 'org_id', 'workspace',
         'INSERT INTO backfills (org_id, workspace_id, id, job_id, job_name, job_version_id, actor_principal, '
         'run_as_principal, operation_id, state, start_at, end_at, step, time_zone, max_concurrency, skip_succeeded, '
         'succeeded_steps, parameters) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', '
         'gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), ''running'', now(), now(), '
         '''1d'', ''UTC'', 1, false, 0, ''{}'')',
         'force = true', false, NULL, false, NULL),
        ('ingest_loads', 'org_id', 'workspace',
         'INSERT INTO ingest_loads (org_id, workspace_id, table_id, connection_id, remote, number, mode, replaces'
         ', run_id) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''public.t'', 1, ''full'', true, g'
         'en_random_uuid())',
         'mode = ''renamed''', false, NULL, false, NULL),
        ('job_run_events', 'org_id', 'workspace',
         'WITH r AS (INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trig'
         'ger_kind, run_as_principal) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''x'', gen_ra'
         'ndom_uuid(), ''queued'', ''manual'', gen_random_uuid()) RETURNING id) INSERT INTO job_run_events (or'
         'g_id, workspace_id, run_id, seq, kind) SELECT {org}, {ws}, id, 1, ''run.state'' FROM r',
         'kind = ''renamed''', false, NULL, false, NULL),
        -- The workspace's MCP compute (CM-T11 slice 1d): one row per workspace, which the fixture already holds,
        -- so the own-scope insert is an upsert of that row.
        ('workspace_agent_settings', 'org_id', 'workspace',
         'INSERT INTO workspace_agent_settings (org_id, workspace_id) VALUES ({org}, {ws}) '
         'ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_agent_settings.version + 1',
         'set_at = now()', false, NULL, false, NULL),
        -- The workspace's allowlist (RT-T3): one per workspace, so its own-scope insert is an upsert too.
        ('network_allowlists', 'org_id', 'workspace',
         'INSERT INTO network_allowlists (org_id, workspace_id, id, mode, updated_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''off'', gen_random_uuid()) '
         'ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = network_allowlists.version + 1',
         'updated_at = now()', false, NULL, false, NULL),
        -- In `al_wa`, the own scope's list.
        ('network_allowlist_entries', 'org_id', 'workspace',
         'INSERT INTO network_allowlist_entries (org_id, workspace_id, allowlist_id, cidr, created_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000021a1'', ''198.51.100.0/24'', gen_random_uuid())',
         'label = ''renamed''', false, NULL, false, NULL),
        -- What the router reports (RT-T3): a count's receipt and an hour's bytes.
        ('router_count_receipts', 'org_id', 'workspace',
         'INSERT INTO router_count_receipts (org_id, workspace_id, router_id, incarnation, minute, key_hash) '
         'VALUES ({org}, {ws}, ''probe'', 1, now(), decode(repeat(''00'', 32), ''hex''))',
         'received_at = now()', false, NULL, false, NULL),
        ('router_bytes', 'org_id', 'workspace',
         'INSERT INTO router_bytes (org_id, workspace_id, id, period_start, copy_id, incarnation, compute_id, path, '
         'bytes_in, bytes_out, connections) VALUES ({org}, {ws}, repeat(''1'', 32), to_timestamp(0), ''r'', 1, '
         'gen_random_uuid(), ''public'', 1, 1, 1)',
         'received_at = now()', false, NULL, false, NULL),
        ('console_statements', 'org_id', 'workspace',
         'WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, '
         'profile, backend, spark_version, owner_principal, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''z'', ''z'', ''zzzzzzzzzzzzzzzzzzzzzzzzzz'', ''shared'', ''small'', ''sql'', ''local'', ''4.1'', '
         'gen_random_uuid(), gen_random_uuid()) RETURNING id) '
         'INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, session_id, '
         'operation_id, idempotency_key, request_hash, expires_at) SELECT {org}, {ws}, gen_random_uuid(), '
         'gen_random_uuid(), ''console'', id, gen_random_uuid(), gen_random_uuid(), ''k'', '
         'decode(repeat(''00'', 32), ''hex''), now() FROM c',
         'page_cursor = ''renamed''', false, NULL, false, NULL),
        ('result_shares', 'org_id', 'workspace',
         'INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) VALUES ({org}, '
         '{ws}, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), ''t'', now() + interval ''1 day'')',
         'title = ''renamed''', false, NULL, false, NULL),
        ('result_share_people', 'org_id', 'workspace',
         'WITH s AS (INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) '
         'VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), ''t'', '
         'now() + interval ''1 day'') RETURNING id) INSERT INTO result_share_people (org_id, workspace_id, share_id, '
         'principal) SELECT {org}, {ws}, id, gen_random_uuid() FROM s',
         'added_at = now()', false, NULL, false, NULL),
        -- The router table (router.md section 4.2): a row names a compute of `wa`.
        ('router_rows', 'org_id', 'workspace',
         'INSERT INTO router_rows (org_id, workspace_id, compute_id, name, content, version) VALUES ({org}, {ws}, '
         '''00000000-0000-4000-8000-0000000009a1'', ''x'', ''{}'', 1)', 'content = ''{}''', false, NULL, false, NULL),
        ('router_changes', 'org_id', 'workspace',
         'INSERT INTO router_changes (org_id, workspace_id, version, name) VALUES ({org}, {ws}, 1000000, ''x'')',
         'content = ''{}''', false, NULL, false, NULL),
        ('idempotency_keys', 'org_id', 'organization',
         'INSERT INTO idempotency_keys (org_id, principal_id, key, request_hash, state, reservation_id, lease_until) '
         'VALUES ({org}, gen_random_uuid(), ''x'', decode(repeat(''00'', 32), ''hex''), ''reserved'', '
         'gen_random_uuid(), now())', 'lease_until = now()', false,
         NULL, false, NULL),
        ('request_budgets', 'org_id', 'organization',
         'INSERT INTO request_budgets (org_id, holder_id, full_at) VALUES ({org}, gen_random_uuid(), now())',
         'full_at = now()', false, NULL, false, NULL),
        ('org_operations', 'org_id', 'organization',
         'INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by) '
         'VALUES ({org}, gen_random_uuid(), ''x'', ''x'', gen_random_uuid(), gen_random_uuid())',
         'kind = ''renamed''', false,
         NULL, false, NULL),
        ('operations', 'org_id', 'workspace',
         'INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''x'', gen_random_uuid(), gen_random_uuid())',
         'kind = ''renamed''', false,
         NULL, false, NULL),
        ('principals', 'org_id', 'organization',
         'INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ({org}, gen_random_uuid(), ''service'', ''x'', ''x'')',
         'name = ''renamed''', false, NULL, false, NULL),
        -- The agents module. An agent is a principal too, so its own-scope insert makes both; the rows of one agent
        -- name the fixture's by its literal id.
        ('agents', 'org_id', 'organization',
         'WITH p AS (INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ({org}, gen_random_uuid(), '
         '''agent'', ''g1'', ''g1'') RETURNING id) INSERT INTO agents (org_id, id, name_key, owner_id, purpose, '
         'created_by) SELECT {org}, id, ''g1'', ''00000000-0000-4000-8000-0000000000c1'', ''x'', gen_random_uuid() '
         'FROM p',
         'software = ''renamed''', false, NULL, false, NULL),
        ('agent_credentials', 'org_id', 'organization',
         'INSERT INTO agent_credentials (org_id, id, agent_id, client_id, secret_hash, created_by, expires_at) '
         'VALUES ({org}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c5'', ''own'', sha256(''s''), '
         'gen_random_uuid(), now())',
         'last_used_at = now()', false, NULL, false, NULL),
        ('agent_suspensions', 'org_id', 'organization',
         'INSERT INTO agent_suspensions (org_id, id, agent_id, cause, suspended_as, suspended_by, tokens_end_at, resumed_at, '
         'resumed_by) VALUES ({org}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c5'', ''request'', ''owner'', '
         'gen_random_uuid(), now(), now(), gen_random_uuid())',
         'reason = ''renamed''', false, NULL, false, NULL),
        -- One row per agent and workspace, which the fixture already holds.
        ('agent_workspace_limits', 'org_id', 'workspace',
         'INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, set_by) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000000c5'', gen_random_uuid()) '
         'ON CONFLICT (org_id, workspace_id, agent_id) DO UPDATE SET version = agent_workspace_limits.version + 1',
         'allow_trigger_run = true', false, NULL, false, NULL),
        ('proposals', 'org_id', 'workspace',
         'INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target, '
         'object_type, object_id, verb, payload, payload_sha256, payload_bytes, expires_at) VALUES ({org}, {ws}, '
         'gen_random_uuid(), ''api'', gen_random_uuid(), ''x'', ''mcp'', ''x'', ''x'', ''job'', ''x'', ''MANAGE'', '
         '''{}'', sha256(''{}''), 2, now())',
         'error_class = ''renamed''', false, NULL, false, NULL),
        ('context_items', 'org_id', 'workspace',
         'INSERT INTO context_items (org_id, workspace_id, id, kind, name, name_key, document, source, created_by) VALUES '
         '({org}, {ws}, gen_random_uuid(), ''term'', ''own'', ''own'', ''{}'', ''glossary'', gen_random_uuid())',
         'state = ''published''', false, NULL, false, NULL),
        ('team_members', 'org_id', 'organization',
         'INSERT INTO team_members (org_id, team_id, principal_id) VALUES ({org}, ''00000000-0000-4000-8000-0000000000c3'', ''00000000-0000-4000-8000-0000000000c1'')',
         'added_at = now()', false, NULL, false, NULL),
        ('workspace_members', 'org_id', 'workspace',
         'INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000000c4'', ''00000000-0000-4000-8000-0000000000c1'')',
         'added_at = now()', false, NULL, false, NULL),
        ('member_preferences', 'org_id', 'workspace',
         'INSERT INTO member_preferences (org_id, workspace_id, principal_id, key, value) VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000000c1'', ''other'', ''1'')',
         'set_at = now()', false, NULL, false, NULL),
        -- One row per subject and workspace, which the fixture already holds.
        ('compute_policies', 'org_id', 'workspace',
         'INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind) VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', ''person'') '
         'ON CONFLICT (org_id, workspace_id, subject_id) DO UPDATE SET version = compute_policies.version + 1',
         'never_allowed = true', false, NULL, false, NULL),
        -- One row for the workspace itself, which the fixture already holds.
        ('maintenance_policies', 'org_id', 'workspace',
         'INSERT INTO maintenance_policies (org_id, workspace_id, id, expiry_keep_days) VALUES ({org}, {ws}, gen_random_uuid(), 30) '
         'ON CONFLICT (org_id, workspace_id, object_id) DO UPDATE SET version = maintenance_policies.version + 1',
         'expiry_enabled = false', false, NULL, false, NULL),
        ('credentials', 'org_id', 'organization',
         'INSERT INTO credentials (org_id, id, principal_id, kind, secret) VALUES ({org}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', ''totp'', ''\x00'')',
         'name = ''renamed''', false, NULL, false, NULL),
        ('oidc_providers', 'org_id', 'organization',
         'INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) VALUES ({org}, gen_random_uuid(), ''x'', ''https://x'', ''x'', ''x'')',
         'name = ''renamed''', false, NULL, false, NULL),
        ('oidc_subjects', 'org_id', 'organization',
         'INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ({org}, ''https://idp'', ''other'', ''00000000-0000-4000-8000-0000000000c1'')',
         'bound_at = now()', false, NULL, false, NULL),
        ('notices', 'org_id', 'organization',
         'INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) VALUES ({org}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', ''x'', ''x'', ''x'')',
         'dismissed_at = now()', false, NULL, false, NULL),
        ('sessions', 'org_id', 'organization',
         'INSERT INTO sessions (org_id, id, hash, principal_id, expires_at) VALUES ({org}, gen_random_uuid(), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), ''00000000-0000-4000-8000-0000000000c1'', now())',
         'client = ''renamed''', false, NULL, false, NULL),
        ('sign_in_steps', 'org_id', 'organization',
         'INSERT INTO sign_in_steps (org_id, hash, principal_id, expires_at) VALUES ({org}, sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), ''00000000-0000-4000-8000-0000000000c1'', now())',
         'tries = 1', false, NULL, false, NULL),
        ('passkey_ceremonies', 'org_id', 'organization',
         'INSERT INTO passkey_ceremonies (org_id, id, kind, principal_id, state, expires_at) VALUES ({org}, gen_random_uuid(), ''register'', ''00000000-0000-4000-8000-0000000000c1'', ''{}'', now())',
         'kind = ''register''', false, NULL, false, NULL),
        ('api_tokens', 'org_id', 'organization',
         'INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, expires_at) VALUES ({org}, gen_random_uuid(), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), ''x'', ''cli'', ''00000000-0000-4000-8000-0000000000c1'', ''x'', now())',
         'name = ''renamed''', false, NULL, false, NULL),
        ('trust_rules', 'org_id', 'organization',
         'INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, created_by) VALUES ({org}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', ''github'', ''https://x'', ''{}'', gen_random_uuid())',
         'token_minutes = 30', false, NULL, false, NULL),
        ('device_requests', 'org_id', 'organization',
         'INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, expires_at) VALUES ({org}, gen_random_uuid(), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), ''x'', now() + interval ''10 minutes'')',
         'polled_at = now()', false, NULL, false, NULL),
        ('flags', 'org_id', 'organization',
         'INSERT INTO flags (org_id, key, owner_id) VALUES ({org}, ''k.'' || replace(gen_random_uuid()::text, ''-'', ''''), gen_random_uuid())',
         'state = ''archived''', false, NULL, false, NULL),
        ('flag_rules', 'org_id', 'organization',
         -- The parent goes in the session's own organization, so another's rule reaches `flag_rules`' own policy.
         'WITH f AS (INSERT INTO flags (org_id, key, owner_id) VALUES (coalesce(nullif(current_setting(''krishiv.org_id'', true), '''')::uuid, {org}), ''k.'' || replace(gen_random_uuid()::text, ''-'', ''''), gen_random_uuid()) RETURNING key) INSERT INTO flag_rules (org_id, flag_key, value) SELECT {org}, key, ''true'' FROM f',
         'version = 2', false, NULL, false, NULL),
        ('oauth_clients', 'org_id', 'organization',
         'INSERT INTO oauth_clients (org_id, id, name, redirect_uris) VALUES ({org}, gen_random_uuid(), ''x'', ARRAY[''http://127.0.0.1/cb''])',
         'name = ''renamed''', false, NULL, false, NULL),
        ('oauth_consents', 'org_id', 'organization',
         'WITH c AS (INSERT INTO oauth_clients (org_id, id, name, redirect_uris) VALUES ({org}, gen_random_uuid(), ''x'', ARRAY[''http://127.0.0.1/cb'']) RETURNING id) '
         'INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, challenge, code_hash, expires_at) SELECT {org}, gen_random_uuid(), id, ''00000000-0000-4000-8000-0000000000a1'', ''00000000-0000-4000-8000-0000000000c1'', ''http://127.0.0.1/cb'', repeat(''x'', 43), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), now() + interval ''1 minute'' FROM c',
         'redirect_uri = ''renamed''', false, NULL, false, NULL),
        ('oauth_refresh_tokens', 'org_id', 'organization',
         'WITH c AS (INSERT INTO oauth_clients (org_id, id, name, redirect_uris) VALUES ({org}, gen_random_uuid(), ''x'', ARRAY[''http://127.0.0.1/cb'']) RETURNING id), '
         's AS (INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, challenge, code_hash, expires_at) SELECT {org}, gen_random_uuid(), id, ''00000000-0000-4000-8000-0000000000a1'', ''00000000-0000-4000-8000-0000000000c1'', ''http://127.0.0.1/cb'', repeat(''x'', 43), sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), now() + interval ''1 minute'' FROM c RETURNING id) '
         'INSERT INTO oauth_refresh_tokens (org_id, token_hash, consent_id) SELECT {org}, sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), id FROM s',
         'used_at = now()', false, NULL, false, NULL),
        ('saved_queries', 'org_id', 'workspace',
         'INSERT INTO saved_queries (org_id, workspace_id, id, name, document, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'' || replace(gen_random_uuid()::text, ''-'', ''''), ''{}'', gen_random_uuid())',
         'version = 2', false, NULL, false, NULL),
        ('dashboards', 'org_id', 'workspace',
         'INSERT INTO dashboards (org_id, workspace_id, id, name, document, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'' || replace(gen_random_uuid()::text, ''-'', ''''), ''{}'', gen_random_uuid())',
         'version = 2', false, NULL, false, NULL),
        ('object_versions', 'org_id', 'workspace',
         'INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author) '
         'VALUES ({org}, {ws}, ''dashboard'', gen_random_uuid(), 1, ''{}'', gen_random_uuid())',
         'note = ''renamed''', false, NULL, false, NULL),
        ('alerts', 'org_id', 'workspace',
         'INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, query_version, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'' || replace(gen_random_uuid()::text, ''-'', ''''), ''{}'', gen_random_uuid(), '
         'gen_random_uuid(), ''{}'', 1, gen_random_uuid())',
         'version = 2', false, NULL, false, NULL),
        -- A child's own-scope insert makes its alert too.
        ('alert_states', 'org_id', 'workspace',
         'WITH a AS (INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, query_version, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'' || replace(gen_random_uuid()::text, ''-'', ''''), ''{}'', gen_random_uuid(), '
         'gen_random_uuid(), ''{}'', 1, gen_random_uuid()) RETURNING id) '
         'INSERT INTO alert_states (org_id, workspace_id, alert_id) SELECT {org}, {ws}, id FROM a',
         'state = ''ok''', false, NULL, false, NULL),
        ('alert_evaluations', 'org_id', 'workspace',
         'WITH a AS (INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, query_version, created_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'' || replace(gen_random_uuid()::text, ''-'', ''''), ''{}'', gen_random_uuid(), '
         'gen_random_uuid(), ''{}'', 1, gen_random_uuid()) RETURNING id) '
         'INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, started_at, ended_at) '
         'SELECT {org}, {ws}, id, gen_random_uuid(), 1, ''ok'', now(), now() FROM a',
         'observed = 2', false, NULL, false, NULL),
        ('sandboxes', 'org_id', 'workspace',
         'INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, cpu_millis, '
         'memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''session'', gen_random_uuid(), ''{}'', 1, 1, 1, ''{}'', now(), now())',
         'version = 2', false, NULL, false, NULL),
        ('sandbox_intervals', 'org_id', 'workspace',
         'INSERT INTO sandbox_intervals (org_id, workspace_id, sandbox_id, profile, cpu_millis, memory_bytes, '
         'disk_bytes, started_at) VALUES ({org}, {ws}, gen_random_uuid(), ''session'', 1, 1, 1, now())',
         'profile = ''renamed''', false, NULL, false, NULL),
        ('webhook_endpoints', 'org_id', 'workspace',
         'INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, position, owner_id) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'', gen_random_uuid()::text, ''https://x'', ''{run.finished}'', ''env:X'', 0, gen_random_uuid())',
         'version = 2', false, NULL, false, NULL),
        ('webhook_deliveries', 'org_id', 'workspace',
         'INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, duration_ms) '
         'VALUES ({org}, {ws}, {ws}, gen_random_uuid(), 1, 1)',
         'attempt = 2', false, NULL, false, NULL),
        ('grants', 'org_id', 'workspace',
         'INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) VALUES ({org}, {ws}, gen_random_uuid(), ''compute'', ''y'', ''RUN'', '''', ''00000000-0000-4000-8000-0000000000c1'', ''00000000-0000-4000-8000-0000000000c1'')',
         'granted_at = now()', false, NULL, false, NULL),
        ('org_grants', 'org_id', 'organization',
         'INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) VALUES ({org}, gen_random_uuid(), ''team'', ''y'', ''MANAGE'', '''', ''00000000-0000-4000-8000-0000000000c1'', ''00000000-0000-4000-8000-0000000000c1'')',
         'granted_at = now()', false, NULL, false, NULL),
        ('grant_versions', 'org_id', 'workspace',
         'INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id) VALUES ({org}, {ws}, ''compute'', ''y'')',
         'version = 1', false, NULL, false, NULL),
        -- One row a workspace and the fixture fills `wa`, so the own-scope insert takes the key's row.
        ('workspace_permission_versions', 'org_id', 'workspace',
         'INSERT INTO workspace_permission_versions (org_id, workspace_id) VALUES ({org}, {ws}) '
         'ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version + 1',
         'version = 1', false, NULL, false, NULL),
        ('role_bindings', 'org_id', 'workspace',
         'INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000000c1'', ''viewer'', ''00000000-0000-4000-8000-0000000000c1'')',
         'bound_at = now()', false, NULL, false, NULL),
        ('org_role_bindings', 'org_id', 'organization',
         'INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ({org}, ''00000000-0000-4000-8000-0000000000c2'', ''org_admin'', ''00000000-0000-4000-8000-0000000000c1'')',
         'bound_at = now()', false, NULL, false, NULL),
        ('invitations', 'org_id', 'organization',
         'INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) VALUES ({org}, sha256(convert_to(gen_random_uuid()::text, ''UTF8'')), ''reset'', ''00000000-0000-4000-8000-0000000000c2'', ''00000000-0000-4000-8000-0000000000c1'', now())',
         'expires_at = now()', false, NULL, false, NULL),
        ('org_quotas', 'org_id', 'organization',
         'INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) VALUES ({org}, gen_random_uuid(), ''other'', 1, ''vcpus'')',
         'version = 2', false, NULL, false, NULL),
        -- One row for the organization, which the fixture already holds.
        ('org_mail', 'org_id', 'organization',
         'INSERT INTO org_mail (org_id) VALUES ({org}) ON CONFLICT (org_id) DO UPDATE SET version = org_mail.version + 1',
         'day_count = 1', false, NULL, false, NULL),
        ('org_settings', 'org_id', 'organization',
         'INSERT INTO org_settings (org_id, key, value) VALUES ({org}, ''other'', ''x'')',
         'value = ''renamed''', false, NULL, false, NULL),
        ('workspace_settings', 'org_id', 'workspace',
         'INSERT INTO workspace_settings (org_id, workspace_id, key, value) VALUES ({org}, {ws}, ''other'', ''x'')',
         'value = ''renamed''', false, NULL, false, NULL),
        ('access_requests', 'org_id', 'workspace',
         'INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), ''job'', ''x'', ARRAY[''READ''])',
         'version = 2', false, NULL, false, NULL),
        ('tags', 'org_id', 'workspace',
         'INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''k'', gen_random_uuid()::text, gen_random_uuid(), gen_random_uuid())',
         'version = 2', false, NULL, false, NULL),
        ('tag_assignments', 'org_id', 'workspace',
         -- The parent goes in the session's own workspace, so another's assignment reaches `tag_assignments`' own policy.
         'WITH t AS (INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) VALUES (coalesce(nullif(current_setting(''krishiv.org_id'', true), '''')::uuid, {org}), coalesce(nullif(current_setting(''krishiv.workspace_id'', true), '''')::uuid, {ws}), gen_random_uuid(), ''k'', gen_random_uuid()::text, gen_random_uuid(), gen_random_uuid()) RETURNING org_id, workspace_id, id) INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by) SELECT {org}, {ws}, gen_random_uuid(), id, ''catalog'', ''y'', gen_random_uuid() FROM t',
         'value = ''renamed''', false, NULL, false, NULL),
  ('tag_policies', 'org_id', 'workspace',
   'WITH t AS (INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) VALUES (coalesce(nullif(current_setting(''krishiv.org_id'', true), '''')::uuid, {org}), coalesce(nullif(current_setting(''krishiv.workspace_id'', true), '''')::uuid, {ws}), gen_random_uuid(), ''k'', gen_random_uuid()::text, gen_random_uuid(), gen_random_uuid()) RETURNING org_id, workspace_id, id) INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) SELECT {org}, {ws}, gen_random_uuid(), id, ''mask'', ''NULL'', gen_random_uuid() FROM t',
   'expression = ''true''', false, NULL, false, NULL),
  ('certifications', 'org_id', 'workspace',
   'INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, certified_by) VALUES ({org}, {ws}, ''table'', gen_random_uuid()::text, ''certified'', ''n'', gen_random_uuid())',
   'note = ''renamed''', false, NULL, false, NULL),
        ('mcp_token_ids', 'org_id', 'workspace',
         'INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) VALUES ({org}, {ws}, gen_random_uuid()::text, ''00000000-0000-4000-8000-0000000000c1'', ''x'', now())',
         'client_id = ''renamed''', false, NULL, false, NULL),
        -- One row a workspace (AO1-5) and the fixture fills `wa`, so the own-scope insert takes the key's row.
        ('sample_installs', 'org_id', 'workspace',
         'INSERT INTO sample_installs (org_id, workspace_id, state, operation_id, created_by) '
         'VALUES ({org}, {ws}, ''installing'', gen_random_uuid(), gen_random_uuid()) '
         'ON CONFLICT (org_id, workspace_id) DO UPDATE SET operation_id = excluded.operation_id',
         'updated_at = now()', false, NULL, false, NULL),
        -- The project deployments. `project_storage` has one row a workspace, which the fixture fills, so its
        -- own-scope insert takes the key's row; a target name has one shared target, so a target's makes its name too.
        ('project_storage', 'org_id', 'workspace',
         'INSERT INTO project_storage (org_id, workspace_id) VALUES ({org}, {ws}) ON CONFLICT (org_id, '
         'workspace_id) DO UPDATE SET created_at = now()',
         'created_at = now()', false, NULL, false, NULL),
        ('project_blobs', 'org_id', 'workspace',
         'INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) VALUES ({org}, {ws}, '
         'sha256(''x''), ''x'', 1)',
         'stored_at = now()', false, 'size = 4', false, NULL),
        ('projects', 'org_id', 'workspace',
         'INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ({org}, {ws}, '
         'gen_random_uuid(), ''x'', ''00000000-0000-4000-8000-0000000000c1'')',
         'created_at = now()', false, 'name = ''lone''', false, NULL),
        ('project_target_names', 'org_id', 'workspace',
         'INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, '
         'created_by) VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000000ea1'', '
         '''x'', false, ''00000000-0000-4000-8000-0000000000c1'')',
         'created_at = now()', false, 'name = ''lone''', false, NULL),
        ('project_targets', 'org_id', 'workspace',
         'WITH n AS (INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, '
         'per_person, created_by) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''00000000-0000-4000-8000-000000000ea1'', ''y'', false, ''00000000-0000-4000-8000-0000000000c1'') '
         'RETURNING id) INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, '
         'per_person, owner_id) SELECT {org}, {ws}, gen_random_uuid(), id, false, '
         '''00000000-0000-4000-8000-0000000000c1'' FROM n',
         'owner_gone_told_at = now()', false, 'per_person', false, NULL),
        ('project_suffixes', 'org_id', 'workspace',
         'INSERT INTO project_suffixes (org_id, workspace_id, person_id, suffix) VALUES ({org}, {ws}, '
         '''00000000-0000-4000-8000-0000000000c4'', ''other'')',
         'suffix = ''renamed''', false, NULL, false, NULL),
        ('project_bundles', 'org_id', 'workspace',
         'INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''x'', ''00000000-0000-4000-8000-0000000000c1'', '
         'sha256(''tar''))',
         'uploaded_at = now()', false, NULL, false, NULL),
        ('project_deployments', 'org_id', 'workspace',
         'INSERT INTO project_deployments (org_id, workspace_id, id, target_id, bundle_hash, '
         'resolved_hash, outcome, deployed_by, ended_at) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''00000000-0000-4000-8000-0000000010a1'', sha256(''tar''), sha256(''set''), ''done'', '
         '''00000000-0000-4000-8000-0000000000c1'', now())',
         'cancel_asked_at = now()', false, NULL, false, NULL),
        ('project_plans', 'org_id', 'workspace',
         'INSERT INTO project_plans (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, '
         'changes, drift, made_by, expires_at) VALUES ({org}, {ws}, gen_random_uuid(), '
         '''00000000-0000-4000-8000-0000000010a1'', sha256(''tar''), sha256(''set''), ''[]'', ''[]'', '
         '''00000000-0000-4000-8000-0000000000c1'', now())',
         'made_at = now()', false, NULL, false, NULL),
        ('project_deployment_resources', 'org_id', 'workspace',
         'INSERT INTO project_deployment_resources (org_id, workspace_id, deployment_id, address, '
         'turn, action, seen_version, drift) VALUES ({org}, {ws}, '
         '''00000000-0000-4000-8000-0000000011a1'', ''job/x'', 1, ''create'', '''', ''[]'')',
         'attempts = 1', false, NULL, false, NULL),
        ('managed_objects', 'org_id', 'workspace',
         'INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, '
         'address, hold, applied) VALUES ({org}, {ws}, ''job'', gen_random_uuid(), '
         '''00000000-0000-4000-8000-0000000010a1'', ''job/x'', ''declared'', ''{}'')',
         'applied = ''{}''', false, NULL, false, NULL),
        ('notebook_sessions', 'org_id', 'workspace',
         'INSERT INTO notebook_sessions (org_id, workspace_id, id, person_id, file_id, compute_id) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', '
         'gen_random_uuid(), gen_random_uuid())',
         'last_used_at = now()', false, NULL, false, NULL),
        ('notebook_kernels', 'org_id', 'workspace',
         'INSERT INTO notebook_kernels (org_id, workspace_id, id, session_id, file_id, person_id, language, kernel_no) '
         'VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), '
         '''00000000-0000-4000-8000-0000000000c1'', ''python'', 1)',
         'outputs_lost = true', false, NULL, false, NULL),
        ('notebook_presence', 'org_id', 'workspace',
         'INSERT INTO notebook_presence (org_id, workspace_id, file_id) '
         'VALUES ({org}, {ws}, gen_random_uuid())',
         'generation = 1', false, NULL, false, NULL),
        ('notebook_snapshots', 'org_id', 'workspace',
         'INSERT INTO notebook_snapshots (org_id, workspace_id, file_id, object, file_version, written_by) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''o'', gen_random_uuid(), '
         '''00000000-0000-4000-8000-0000000000c1'')',
         'object = ''renamed''', false, NULL, false, NULL),
        ('git_copies', 'org_id', 'workspace',
         'INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-0000000000c1'', '
         '''https://git.example/r'', ''main'', ''own'', gen_random_uuid())',
         'ahead = 1', false, NULL, false, NULL),
        ('git_operations', 'org_id', 'workspace',
         'INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind) '
         'VALUES ({org}, {ws}, gen_random_uuid(), ''00000000-0000-4000-8000-000000001ea1'', ''status'')',
         'sandbox_id = gen_random_uuid()', false, NULL, false, NULL),
        ('git_operation_paths', 'org_id', 'workspace',
         'INSERT INTO git_operation_paths (org_id, workspace_id, operation_id, path) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001fa1'', ''own.py'')',
         'file_id = gen_random_uuid()', false, NULL, false, NULL),
        ('git_conflicts', 'org_id', 'workspace',
         'INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-000000001ea1'', 2, ''own.py'', 1, sha256(''a''))',
         'state = ''mine''', false, NULL, false, NULL),
        ('outbox', 'org_id', 'organization',
         'INSERT INTO outbox (org_id, id, type, subject_type, subject_id, seq, actor, data, schema) '
         'VALUES ({org}, gen_random_uuid(), ''x.made'', ''x'', gen_random_uuid(), 1, ''{}'', ''{}'', 1)',
         'data = ''{"renamed": true}''', false, NULL, true, 'data'),
        -- The records tables (REC-A): history and audit records are append-only and relay-positioned, so the
        -- application role inserts and reads them only.
        ('query_history', 'org_id', 'workspace',
         'INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, '
         'state, seq, ended_by) VALUES ({org}, {ws}, ''cmp-1'', ''ses-1'', gen_random_uuid()::text, now(), '
         '''mem-1'', ''finished'', 3, ''engine'')',
         'statement_text = ''renamed''', false, NULL, true, 'statement_text'),
        -- A query's live row (AU-T3): the ingest loop writes it, so not positioned.
        ('query_live', 'org_id', 'workspace',
         'INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq) '
         'VALUES ({org}, {ws}, ''cmp-1'', ''ses-1'', gen_random_uuid()::text, ''mem-1'', ''running'', 2)',
         'task_key = ''renamed''', false, NULL, false, NULL),
        ('ingest_positions', 'org_id', 'organization',
         'INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position) '
         'VALUES ({org}, ''cmp-1'', ''mem-1'', gen_random_uuid()::text, ''{"line": 1}'')',
         'updated_at = now()', false, NULL, false, NULL),
        ('ingest_gaps', 'org_id', 'organization',
         'INSERT INTO ingest_gaps (org_id, compute_id, member_id, stream, generation) '
         'VALUES ({org}, ''cmp-1'', ''mem-1'', ''events'', (random() * 1000000000)::bigint + 10)',
         'lost_to = now()', false, NULL, false, NULL),
        ('usage_hour_state', 'org_id', 'workspace',
         'INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys) '
         'VALUES ({org}, {ws}, ''cmp-1'', gen_random_uuid()::text, ''2026-12-13 10:00Z'', ''{}'')',
         'corrected_us = 1', false, NULL, false, NULL),
        ('usage_hours', 'org_id', 'workspace',
         'INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, '
         'compute_size, billable, attribution, quantity_us) VALUES ({org}, {ws}, ''2026-12-13 10:00Z'', ''cmp-1'', '
         '''c'', ''mem-1'', ''small'', true, ''idle'', 1)',
         'compute_name = ''renamed''', false, NULL, false, NULL),
        ('usage_day_sums', 'org_id', 'workspace',
         'INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, '
         'quantity_us, final_us) VALUES ({org}, {ws}, ''job'', gen_random_uuid()::text, ''2026-12-13'', ''small'', '
         '4, 1, 1)',
         'final_us = 2', false, NULL, false, NULL),
        ('cost_tag_values', 'org_id', 'workspace',
         'INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted) '
         'VALUES ({org}, {ws}, ''2026-12-01'', ''project'', gen_random_uuid()::text, ''client'', true)',
         'source = ''object''', false, NULL, false, NULL),
        ('usage_late_records', 'org_id', 'workspace',
         'INSERT INTO usage_late_records (org_id, workspace_id, compute_id, session_id, query_id, ended_at) '
         'VALUES ({org}, {ws}, ''cmp-1'', ''s'', ''q'', ''2026-12-13 10:00Z'')',
         'session_id = ''renamed''', false, NULL, false, NULL),
        ('budgets', 'org_id', 'workspace',
         'INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, forecast, '
         'anomaly, created_by) VALUES ({org}, {ws}, gen_random_uuid(), gen_random_uuid()::text, ''workspace'', '''', '
         '''core_hours'', 100, ''{80}'', true, true, gen_random_uuid())',
         'amount = 2', false, NULL, false, NULL),
        ('budget_alerts', 'org_id', 'workspace',
         'INSERT INTO budget_alerts (org_id, workspace_id, budget_id, month, kind, level) VALUES ({org}, {ws}, '
         '(SELECT id FROM budgets WHERE org_id = {org} LIMIT 1), ''2026-12-01'', ''anomaly'', '
         'gen_random_uuid()::text)',
         'created_at = now()', false, NULL, false, NULL),
        ('budget_stops', 'org_id', 'workspace',
         'INSERT INTO budget_stops (org_id, workspace_id, budget_id, month, spent, amount, include_jobs, dimension, '
         'value) VALUES ({org}, {ws}, (SELECT id FROM budgets WHERE org_id = {org} AND name = ''spare''), '
         '''2026-12-01'', 1, 100, false, ''workspace'', '''')',
         'spent = 2', false, NULL, false, NULL),
        -- A query's stored diagnosis, its queue and the workspace's first pass (OP-1 piece 6): not positioned.
        ('query_diagnoses', 'org_id', 'workspace',
         'INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, '
         'history_order, cause, rule, rules_version, facts) VALUES ({org}, {ws}, ''cmp-1'', ''ses-1'', '
         'gen_random_uuid()::text, now(), 1, ''unknown'', ''none'', 1, ''{}'')',
         'rule = ''renamed''', false, NULL, false, NULL),
        -- A failed statement's message.
        ('query_errors', 'org_id', 'workspace',
         'INSERT INTO query_errors (org_id, workspace_id, compute_id, session_id, query_id, owner_principal, '
         'error_message) VALUES ({org}, {ws}, ''cmp-1'', ''ses-1'', gen_random_uuid()::text, gen_random_uuid(), ''m'')',
         'error_message = ''renamed''', false, NULL, false, NULL),
        ('query_diagnoses_due', 'org_id', 'workspace',
         'INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at) '
         'VALUES ({org}, {ws}, ''cmp-1'', ''ses-1'', gen_random_uuid()::text, now(), now())',
         'tries = 1', false, NULL, false, NULL),
        ('query_diagnoses_first_pass', 'org_id', 'workspace',
         'INSERT INTO query_diagnoses_first_pass (org_id, workspace_id) VALUES ({org}, {ws}) '
         'ON CONFLICT (org_id, workspace_id) DO UPDATE SET began_at = now()',
         'began_at = now()', false, NULL, false, NULL),
        -- Lineage (LI-1a): the events are relay-positioned, the edges and the view edges are not.
        ('lineage_events', 'org_id', 'workspace',
         'INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, source_node, '
         'source_kind, target_node, target_kind, principal_id, principal_kind, is_copy) VALUES ({org}, {ws}, '
         'gen_random_uuid(), now(), date_trunc(''day'', now(), ''UTC''), ''ingest'', ''ingest'', '
         'gen_random_uuid()::text, ''path:a'', ''path'', ''path:b'', ''path'', ''p-1'', ''service'', false)',
         'source_name = ''renamed''', false, NULL, true, 'source_name'),
        ('lineage_edges', 'org_id', 'workspace',
         'INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, target_kind, '
         'first_seen_at, last_seen_at, event_count, last_event_id, last_principal_id) VALUES ({org}, {ws}, '
         '''path:'' || gen_random_uuid(), ''path:b'', ''ingest'', ''path'', ''path'', now(), now(), 1, '
         'gen_random_uuid(), ''p-1'')',
         'source_name = ''renamed''', false, NULL, false, NULL),
        -- A view's lineage state comes with the view (a trigger); the fixture took the state of `vwl_wa` away again.
        ('lineage_views', 'org_id', 'workspace',
         'INSERT INTO lineage_views (org_id, workspace_id, view_id) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000099a1'')',
         'attempts = 1', false, NULL, false, NULL),
        ('lineage_view_edges', 'org_id', 'workspace',
         'INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind) '
         'VALUES ({org}, {ws}, ''00000000-0000-4000-8000-0000000005a1'', 1, ''path:'' || gen_random_uuid(), ''path'')',
         'incomplete = true', false, NULL, false, NULL),
        -- An alert rule, its state and an event (OP-1 piece 5): not positioned.
        ('alert_rules', 'org_id', 'workspace',
         'INSERT INTO alert_rules (org_id, workspace_id, id, name, kind, params, created_by) VALUES ({org}, {ws}, '
         '''alr_'' || lpad(floor(random() * 1e15)::bigint::text, 26, ''0''), ''r'', ''query_long'', '
         '''{"seconds": 600}'', ''p-1'')',
         'version = 2', false, NULL, false, NULL),
        ('alert_rule_state', 'org_id', 'workspace',
         'INSERT INTO alert_rule_state (org_id, workspace_id, rule_id) VALUES ({org}, {ws}, '
         '''alr_00000000000000000000000001'') ON CONFLICT (org_id, workspace_id, rule_id) DO UPDATE SET armed_at = now()',
         'last_evaluated_at = now()', false, NULL, false, NULL),
        ('alert_events', 'org_id', 'workspace',
         'INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, '
         'subject_id, figures) VALUES ({org}, {ws}, ''alr_00000000000000000000000001'', ''r'', ''queue_wait'', '
         'now(), ''workspace'', gen_random_uuid()::text, ''{}'')',
         'notified_at = now()', false, NULL, false, NULL),
        ('agent_activity', 'org_id', 'workspace',
         'INSERT INTO agent_activity (org_id, workspace_id, event_time, call_id, principal_id, principal_kind, '
         'surface, tool, tool_class, vocabulary_version, inputs_redacted, outcome, latency_ms, support_id) '
         'VALUES ({org}, {ws}, now(), gen_random_uuid()::text, ''p'', ''agent'', ''platform_mcp'', ''server_status'', '
         '''read'', ''v1'', ''{}'', ''ok'', 1, ''s'')',
         'tool = ''renamed''', false, NULL, true, 'tool'),
        ('audit_records', 'org_id', 'workspace',
         'INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome) '
         'VALUES ({org}, {ws}, now(), gen_random_uuid(), ''platform'', ''job.create'', ''allowed'')',
         'details = ''{"renamed": true}''', false, NULL, true, 'details'),
        ('org_audit_records', 'org_id', 'organization',
         'INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) '
         'VALUES ({org}, now(), gen_random_uuid(), ''platform'', ''workspace.create'', ''allowed'')',
         'details = ''{"renamed": true}''', false, NULL, true, 'details'),
        ('audit_denial_counts', 'org_id', 'workspace',
         'INSERT INTO audit_denial_counts (org_id, workspace_id, key_hash, minute, key_level, name) '
         'VALUES ({org}, {ws}, sha256(gen_random_uuid()::text::bytea), date_trunc(''minute'', now()), '
         '''workspace_name'', ''ws'')',
         'name = ''renamed''', false, NULL, false, NULL),
        ('org_audit_denial_counts', 'org_id', 'organization',
         'INSERT INTO org_audit_denial_counts (org_id, key_hash, minute, key_level, principal_id) '
         'VALUES ({org}, sha256(gen_random_uuid()::text::bytea), date_trunc(''minute'', now()), ''principal'', '
         '''p-1'')',
         'action = ''renamed''', false, NULL, false, NULL),
        ('retention_settings', 'org_id', 'workspace',
         'INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) '
         'VALUES ({org}, {ws}, ''usage'', 30, ''p-1'')',
         'set_by = ''renamed''', false, NULL, false, NULL),
        ('org_retention_settings', 'org_id', 'organization',
         'INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ({org}, ''usage'', 90, ''p-1'')',
         'set_by = ''renamed''', false, NULL, false, NULL),
        ('legal_holds', 'org_id', 'organization',
         'INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ({org}, gen_random_uuid(), ''case'', ''p-1'')',
         'reason = ''renamed''', false, NULL, false, NULL),
        -- The export cursors (AU-T8): no writer yet, but the application role's wall is the helper's.
        ('org_audit_exports', 'org_id', 'organization',
         'INSERT INTO org_audit_exports (org_id, target, position) VALUES ({org}, ''parquet'', 1)',
         'state = ''renamed''', false, NULL, false, NULL),
        ('system_exports', 'org_id', 'workspace',
         'INSERT INTO system_exports (org_id, workspace_id, table_name, position) '
         'VALUES ({org}, {ws}, gen_random_uuid()::text, 1)',
         'state = ''renamed''', false, NULL, false, NULL),
        -- A day's digest is written once; only its files are named later.
        ('audit_digests', 'org_id', 'organization',
         'INSERT INTO audit_digests (org_id, holder, day, row_count, sha256) '
         'VALUES ({org}, gen_random_uuid()::text, ''2026-01-02'', 0, sha256(''''))',
         'files = ''[]''', false, NULL, false, NULL),
        -- A key's record (storage.md section 4.4): the application role counts hand-outs on it, and deletes none.
        ('vended_keys', 'org_id', 'organization',
         'INSERT INTO vended_keys (org_id, at, key_id, principal_id, object_id, mode, prefix, expires_at, support_id) '
         'VALUES ({org}, now(), gen_random_uuid(), ''usr_1'', ''vol_1'', ''read'', ''o/x/'', '
         'now() + interval ''1 minute'', ''s'')',
         'handouts = 1, last_handed_at = now()', false, NULL, false, NULL)
$fn$;

CREATE FUNCTION tap_tests.setup_fixture() RETURNS SETOF text LANGUAGE plpgsql AS $fn$
BEGIN
    INSERT INTO organizations (id, name, name_key)
    VALUES (tap_tests.id('a'), 'a', 'a'), (tap_tests.id('b'), 'b', 'b');
    INSERT INTO endpoint_labels (region, label)
    VALUES ('local', 'wa'), ('local', 'wa2'), ('local', 'wb'), ('local', 'spare'), ('local', 'lone-a'),
           ('local', 'lone-b');
    INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region)
    VALUES (tap_tests.id('a'), tap_tests.id('wa'), 'wa', 'wa', 'wa', 'local'),
           (tap_tests.id('a'), tap_tests.id('wa2'), 'wa2', 'wa2', 'wa2', 'local'),
           (tap_tests.id('b'), tap_tests.id('wb'), 'wb', 'wb', 'wb', 'local');
    -- One workspace per organization that no fixture row references, for the counted delete of `workspaces`.
    INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region)
    VALUES (tap_tests.id('a'), gen_random_uuid(), 'lone', 'lone', 'lone-a', 'local'),
           (tap_tests.id('b'), gen_random_uuid(), 'lone', 'lone', 'lone-b', 'local');
    -- The catalog (CT-T1): per workspace a catalog, a schema, and per phase-1 kind an object with its kind row and
    -- a spare object without one; per organization a held old name. Per workspace also a catalog and a schema
    -- named `lone` that nothing references, for the counted deletes of `catalogs` and `schemas`.
    INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until)
    SELECT tap_tests.id(o), tap_tests.id(w), 'old-' || w, now() + interval '90 days'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('ca_' || w), w, w, 'managed', 'workspace',
           gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'lone', 'lone', 'managed', gen_random_uuid(),
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('sc_' || w), tap_tests.id('ca_' || w), 'shared', 'shared',
           gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('ca_' || w), 'lone', 'lone',
           gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(k.p || '_' || w), tap_tests.id('sc_' || w), k.kind,
           k.ns, k.p, k.p, gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w),
         (VALUES ('tb', 'table', 'relation'), ('tbs', 'table', 'relation'), ('vw', 'view', 'relation'),
                 ('vws', 'view', 'relation'), ('vwl', 'view', 'relation'), ('fn', 'function', 'function'), ('fns', 'function', 'function'),
                 ('vo', 'volume', 'volume'), ('vos', 'volume', 'volume'), ('se', 'secret', 'secret'),
                 ('ses', 'secret', 'secret'), ('mv', 'metric_view', 'relation'), ('mvs', 'metric_view', 'relation'))
             AS k (p, kind, ns);
    INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('tb_' || w), 'iceberg', 's3://x/' || w, true,
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(k.p || '_' || w), '{"spark": "SELECT 1"}', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w), (VALUES ('vw'), ('vwl')) AS k (p);
    DELETE FROM lineage_views WHERE view_id IN (SELECT tap_tests.id('vwl_' || w) FROM (VALUES ('wa'), ('wa2'), ('wb')) AS f (w));
    INSERT INTO metric_views (org_id, workspace_id, object_id, yaml, spec_version, source_type, source_text,
                              resolved_in, parse_options, fields, schema_json, created_by_statement, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('mv_' || w), 'x', '0.1', 'sql', 'SELECT 1', '{}', '{}',
           '{"dimensions": [], "measures": []}', '{}', gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The secrets' store: each organization's key version 1, and a secret with version 1 per workspace.
    INSERT INTO org_keys (org_id, version, state, root_key_ref, wrapped)
    SELECT tap_tests.id(o), 1, 'active', 'file:rk_t', decode(repeat('00', 28), 'hex') FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('se_' || w), 'generic', 1, gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO secret_versions (org_id, workspace_id, secret_id, version, kind, org_key_version, dk_nonce, dk,
                                 value_nonce, ct, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('se_' || w), 1, 'generic', 1,
           decode(repeat('00', 12), 'hex'), decode(repeat('00', 48), 'hex'), decode(repeat('00', 12), 'hex'),
           decode(repeat('00', 17), 'hex'), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('fn_' || w), 'sql', '{}', '1', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The volumes (CT-T5): per workspace a volume with a file, and the file's handle and version.
    INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('vo_' || w), 'managed', 's3://x/' || w, gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('fl_' || w), tap_tests.id('vo_' || w), 'a.csv',
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, if_version, staging_key,
                                    expires_at, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('fl_' || w), gen_random_uuid(),
           gen_random_uuid(), 'v/x/.staging/h', now(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('fl_' || w), 1, 'outside', true,
           'copied', 'v/' || w || '/a.csv'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- What a commit writes (CT-T4).
    INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('tb_' || w), 1, 's3://x/m', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version)
    SELECT org_id, workspace_id, id, 1, 1, 2 FROM objects WHERE kind = 'table';
    INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before)
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'expiry', now() FROM objects WHERE kind = 'table';
    INSERT INTO table_scan_stats (org_id, workspace_id, table_id, day, scans)
    SELECT org_id, workspace_id, id, current_date, 1 FROM objects WHERE kind = 'table';
    INSERT INTO table_quality_state (org_id, workspace_id, table_id, muted_at)
    SELECT org_id, workspace_id, id, now() FROM objects WHERE kind = 'table';
    INSERT INTO table_loads (org_id, workspace_id, table_id, first_at, last_at, commits)
    SELECT org_id, workspace_id, id, now(), now(), 1 FROM objects WHERE kind = 'table';
    INSERT INTO refused_commits (org_id, workspace_id, table_id, metadata_location, reason)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('tb_' || w), 's3://x/r', 'dismissed'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- Branches (C2): `br_<w>` holds `tb_<w>`, `brs_<w>` holds nothing yet.
    INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(p || '_' || w), p, p, 'workspace', gen_random_uuid(),
           now() + interval '1 day'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w), (VALUES ('br'), ('brs')) AS k (p);
    INSERT INTO branch_tables (org_id, workspace_id, branch_id, table_id, base_metadata_location)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('br_' || w), tap_tests.id('tb_' || w), 's3://x/m'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO schema_byte_deltas (org_id, workspace_id, id, schema_id, bytes, source)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('sc_' || w), 1, 'commit'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO quotas (org_id, workspace_id, id, quota, limit_value, unit)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'personal_storage', 1, 'bytes'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO quota_usage (org_id, workspace_id, quota, holder_id, in_use, state)
    SELECT tap_tests.id(o), tap_tests.id(w), 'personal_storage', gen_random_uuid(), 1, 'ok'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The computes (CM-T1): per workspace a compute with a member, an interval and an event; its claim (CM-T4).
    INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, spark_version,
                          owner_principal, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w), 'default', 'default', 'abcdefghijklmnopqrstuvwxyz',
           'shared', 'small', 'sql', 'local', '4.1', gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, accepts_new)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('mb_' || w), tap_tests.id('cm_' || w), 'small', 'start',
           true
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('mb_' || w), repeat('s', 22),
           decode(repeat('00', 32), 'hex'), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, started_at,
                                   billable, bill_reason, start_kind, start_path)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('cm_' || w), 'default',
           tap_tests.id('mb_' || w), 'small', now(), true, 'normal', 'person', 'cold'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, message,
                                actor, at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('cm_' || w), 'default',
           tap_tests.id('mb_' || w), 1, 'Starting', 'x', 'platform', now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_claims (org_id, workspace_id, compute_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO workspace_agent_settings (org_id, workspace_id, default_mcp_compute_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO network_allowlists (org_id, workspace_id, id, mode, updated_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('al_' || w), 'allowlist', tap_tests.id('pa')
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO network_allowlist_entries (org_id, workspace_id, allowlist_id, cidr, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('al_' || w), '192.0.2.0/24', tap_tests.id('pa')
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, session_id,
                                    operation_id, idempotency_key, request_hash, expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), gen_random_uuid(), 'console', tap_tests.id('cm_' || w),
           gen_random_uuid(), gen_random_uuid(), w, decode(repeat('00', 32), 'hex'), now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('rs_' || w), gen_random_uuid(), gen_random_uuid(), w,
           now() + interval '1 day'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO result_share_people (org_id, workspace_id, share_id, principal)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('rs_' || w), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO router_rows (org_id, workspace_id, compute_id, name, content, version)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w), w, '{}', 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO router_changes (org_id, workspace_id, version, name)
    SELECT tap_tests.id(o), tap_tests.id(w), 1, w
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- A wake of each compute (RT-T2, guard 2).
    INSERT INTO compute_wakes (org_id, workspace_id, id, compute_id, source_addr, started)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('cm_' || w), '192.0.2.1', true
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- A decision of Auto's for each compute (RT2-a1).
    INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, to_value,
                                        reason)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('cm_' || w), now(), 'idle_timeout', 600,
           450, 'idle_unused'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- A report token, a read position and the report state of each compute.
    INSERT INTO compute_report_tokens (org_id, workspace_id, compute_id, id, token_hash, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w), gen_random_uuid(), sha256(w::bytea),
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_report_positions (org_id, workspace_id, compute_id, ring, segment, byte_offset)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w), 'main', 0, 0
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_report_state (org_id, workspace_id, compute_id, day, hour_started_at)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('cm_' || w), current_date, now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The pipelines module: per workspace a pipeline with its version, a file, a dataset's source and its folder's claim.
    INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, current_version_id,
                           created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pl_' || w), w, w, gen_random_uuid(), 's3://b/' || w,
           tap_tests.id('plv_' || w), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('plv_' || w), tap_tests.id('pl_' || w), 1, '[]', 'api',
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_files (org_id, workspace_id, hash, bytes, size)
    SELECT tap_tests.id(o), tap_tests.id(w), sha256('x'), 'x', 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, source_name, version)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('pl_' || w), gen_random_uuid(), 'd', 's', 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- `pl_wa2` has no claim: the claims' own insert makes it.
    INSERT INTO pipeline_storage_claims (org_id, storage_uri, pipeline_workspace_id, pipeline_id)
    SELECT tap_tests.id(o), 's3://b/' || w, tap_tests.id(w), tap_tests.id('pl_' || w)
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    -- Per pipeline a run that is over, with a refresh and an event.
    INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, requested_by,
                         request_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('upd_' || w), tap_tests.id('pl_' || w), gen_random_uuid(),
           'completed', 'manual', gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id,
                             compute_generation, outcome, closed_at)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pl_' || w), tap_tests.id('upd_' || w), gen_random_uuid(),
           1, gen_random_uuid(), 1, 'ended', now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_leases (org_id, workspace_id, pipeline_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pl_' || w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, state)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('upd_' || w), 'd', 'completed'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('upd_' || w), 1, 'run.state', 'platform'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- Per pipeline a stream of changes with an event and a request to sync it again.
    INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object,
                                target_table, mode, state)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('st_' || w), 'pipeline', tap_tests.id('pl_' || w),
           gen_random_uuid(), 'public.orders', 'c.s.orders', 'cdc', 'streaming'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO ingest_events (org_id, workspace_id, stream_id, seq, kind)
    SELECT org_id, workspace_id, id, 1, 'state' FROM ingest_streams;
    INSERT INTO resync_requests (org_id, workspace_id, id, stream_id, state, reason, estimate, requested_by, expires_at)
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'estimated', 'x', '{}', gen_random_uuid(), now()
    FROM ingest_streams;
    -- Per pipeline a dataset, held by the pipeline's run, with a day of use.
    INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('pl_' || w), 'd', 'materialized_view'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id)
    SELECT d.org_id, d.workspace_id, d.id, tap_tests.id('upd_' || w)
    FROM (VALUES ('wa'), ('wa2'), ('wb')) AS f (w) JOIN pipeline_datasets d ON d.workspace_id = tap_tests.id(w);
    INSERT INTO dataset_usage_daily (org_id, workspace_id, dataset_id, day, reads)
    SELECT org_id, workspace_id, id, current_date, 1 FROM pipeline_datasets;
    INSERT INTO check_results (org_id, workspace_id, update_id, dataset_name, check_name, action, scope)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('upd_' || w), 'd', 'c', 'warn', 'table'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO pipeline_triggers (org_id, workspace_id, id, pipeline_id, kind, spec, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('pl_' || w), 'cron', '{}',
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- Per pipeline a stream of changes with an event and a request to sync it again.
    INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object,
                                target_table, mode, state)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'pipeline', tap_tests.id('pl_' || w),
           gen_random_uuid(), 'public.t', 't', 'cdc', 'streaming'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO ingest_events (org_id, workspace_id, stream_id, seq, kind)
    SELECT org_id, workspace_id, id, 1, 'state' FROM ingest_streams;
    INSERT INTO resync_requests (org_id, workspace_id, id, stream_id, state, reason, estimate, requested_by, expires_at)
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'estimated', 'r', '{}', gen_random_uuid(), now()
    FROM ingest_streams;
    -- The jobs module: per workspace a job with a version and a trigger, and a run with an attempt, a task
    -- value and an event.
    INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_principal, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('job_' || w), w, w, gen_random_uuid(), gen_random_uuid(),
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source,
                              created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('jobv_' || w), tap_tests.id('job_' || w), 1, '{}',
           decode('00', 'hex'), 'api', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('job_' || w), 'cron', '{}',
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind,
                      run_as_principal)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('run_' || w), tap_tests.id('job_' || w), w,
           tap_tests.id('jobv_' || w), 'queued', 'manual', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind,
                               job_version_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('run_' || w), 'a', 0, 1, 'pending', 'sql',
           tap_tests.id('jobv_' || w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO task_values (org_id, workspace_id, run_id, task_key, name, value, attempt)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('run_' || w), 'a', 'n', '1', 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO job_run_events (org_id, workspace_id, run_id, seq, kind)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('run_' || w), 1, 'run.state'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO router_count_receipts (org_id, workspace_id, router_id, incarnation, minute, key_hash)
    SELECT tap_tests.id(o), tap_tests.id(w), 'r', 1, now(), decode(repeat('00', 32), 'hex')
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO router_bytes (org_id, workspace_id, id, period_start, copy_id, incarnation, compute_id, path,
                              bytes_in, bytes_out, connections)
    SELECT tap_tests.id(o), tap_tests.id(w), repeat('0', 32), to_timestamp(0), 'r', 1, tap_tests.id('cm_' || w),
           'public', 1, 1, 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO ingest_loads (org_id, workspace_id, table_id, connection_id, remote, number, mode, replaces, run_id)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), gen_random_uuid(), 'public.t', 1, 'full', true,
           tap_tests.id('run_' || w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO backfills (org_id, workspace_id, id, job_id, job_name, job_version_id, actor_principal,
                           run_as_principal, operation_id, state, start_at, end_at, step, time_zone,
                           max_concurrency, skip_succeeded, succeeded_steps, parameters)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('job_' || w), w,
           tap_tests.id('jobv_' || w), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), 'running', now(), now(),
           '1d', 'UTC', 1, false, 0, '{}'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO idempotency_keys (org_id, principal_id, key, request_hash, state, reservation_id, lease_until)
    SELECT tap_tests.id(o), gen_random_uuid(), o, decode(repeat('00', 32), 'hex'), 'reserved', gen_random_uuid(),
           now()
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO request_budgets (org_id, holder_id, full_at)
    SELECT tap_tests.id(o), gen_random_uuid(), now() FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by)
    SELECT tap_tests.id(o), gen_random_uuid(), o, 'x', gen_random_uuid(), gen_random_uuid()
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), w, 'x', gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- Identity and access (SH1-1): per organization a person and a team with a row in every organization table,
    -- and per workspace the person's row in every workspace table.
    INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key)
    SELECT tap_tests.id(o), tap_tests.id('p' || o), 'person', o, o, o || '@example.com', o || '@example.com'
    FROM unnest(ARRAY['a', 'b']) AS o;
    -- A second person each, not yet a workspace member: `workspace_members`' insert probe adds `qa` (membership is
    -- a person's only; the table checks no kind, the handler does).
    INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key)
    SELECT tap_tests.id(o), tap_tests.id('q' || o), 'person', 'q' || o, 'q' || o, 'q' || o || '@example.com',
           'q' || o || '@example.com'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO principals (org_id, id, kind, name, name_key)
    SELECT tap_tests.id(o), tap_tests.id(t || o), 'team', t || o, t || o
    FROM unnest(ARRAY['a', 'b']) AS o, unnest(ARRAY['t', 'u']) AS t;
    INSERT INTO team_members (org_id, team_id, principal_id)
    SELECT tap_tests.id(o), tap_tests.id('t' || o), tap_tests.id('p' || o) FROM unnest(ARRAY['a', 'b']) AS o;
    -- A connection per workspace; its owner is a principal of the organization.
    INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, database_identity, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(w), 'shop', 'shop', 'postgres', tap_tests.id('p' || o),
           'db:5432/shop', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by)
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'shop', 'watched', 'active', created_by FROM connections;
    INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, database_identity, created_by)
    SELECT org_id, workspace_id, gen_random_uuid(), 'spare', 'spare', kind, owner_id, 'db:5432/spare', created_by
    FROM connections;
    -- A storage credential per workspace, with the workspace's own id, and an external location on it; and a spare
    -- one that no location names.
    INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(w), 'lake', 'lake', 'aws', '{}', tap_tests.id('p' || o),
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'spare', 'spare', 'aws', '{}', tap_tests.id('p' || o),
           gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO external_locations (org_id, workspace_id, id, name, name_key, url, credential_id, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'landing', 'landing', 's3://x/landing',
           tap_tests.id(w), tap_tests.id('p' || o), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO credentials (org_id, id, principal_id, kind, secret)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id('p' || o), 'password', '\x00'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id('p' || o), 'x', 'x', 'x' FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref)
    SELECT tap_tests.id(o), gen_random_uuid(), o, 'https://idp', o, 'secret/' || o FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id)
    SELECT tap_tests.id(o), 'https://idp', o, tap_tests.id('p' || o) FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO sessions (org_id, id, hash, principal_id, expires_at)
    SELECT tap_tests.id(o), gen_random_uuid(), sha256(convert_to('s' || o, 'UTF8')), tap_tests.id('p' || o),
           now() + interval '1 hour'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO sign_in_steps (org_id, hash, principal_id, expires_at)
    SELECT tap_tests.id(o), sha256(convert_to('k' || o, 'UTF8')), tap_tests.id('p' || o), now() + interval '5 minutes'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO passkey_ceremonies (org_id, id, kind, principal_id, state, expires_at)
    SELECT tap_tests.id(o), gen_random_uuid(), 'register', tap_tests.id('p' || o), '{}', now() + interval '5 minutes'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, expires_at)
    SELECT tap_tests.id(o), gen_random_uuid(), sha256(convert_to('t' || o, 'UTF8')), 'kp_', 'personal',
           tap_tests.id('p' || o), o, now() + interval '1 day'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, created_by)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id('p' || o), 'github',
           'https://token.actions.githubusercontent.com', '{}', tap_tests.id('p' || o)
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, expires_at)
    SELECT tap_tests.id(o), gen_random_uuid(), sha256(convert_to('d' || o, 'UTF8')), sha256(convert_to('u' || o, 'UTF8')),
           'krishiv', now() + interval '10 minutes'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO flags (org_id, key, owner_id)
    SELECT tap_tests.id(o), 'console.x', gen_random_uuid() FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO flag_rules (org_id, flag_key, value)
    SELECT tap_tests.id(o), 'console.x', 'true' FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO oauth_clients (org_id, id, name, redirect_uris)
    SELECT tap_tests.id(o), tap_tests.id('p' || o), 'client', ARRAY['http://127.0.0.1/cb']
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, challenge, code_hash,
                                expires_at)
    SELECT tap_tests.id(o), tap_tests.id('p' || o), tap_tests.id('p' || o), tap_tests.id('w' || o),
           tap_tests.id('p' || o), 'http://127.0.0.1/cb', repeat('x', 43), sha256(convert_to('c' || o, 'UTF8')),
           now() + interval '1 minute'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO oauth_refresh_tokens (org_id, token_hash, consent_id)
    SELECT tap_tests.id(o), sha256(convert_to('r' || o, 'UTF8')), tap_tests.id('p' || o)
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by)
    SELECT tap_tests.id(o), gen_random_uuid(), 'team', 'x', 'MANAGE', '', tap_tests.id('p' || o), tap_tests.id('p' || o)
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by)
    SELECT tap_tests.id(o), tap_tests.id('p' || o), 'org_admin', tap_tests.id('p' || o)
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at)
    SELECT tap_tests.id(o), sha256(convert_to('i' || o, 'UTF8')), 'invite', tap_tests.id('p' || o),
           tap_tests.id('p' || o), now() + interval '7 days'
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_quotas (org_id, id, quota, limit_value, unit)
    SELECT tap_tests.id(o), gen_random_uuid(), 'compute_vcpus', 8, 'vcpus' FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_mail (org_id, host, port, encryption, from_address, from_name)
    SELECT tap_tests.id(o), 'mail.example', 25, 'none', 'a@example.com', '' FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO org_settings (org_id, key, value)
    SELECT tap_tests.id(o), 'sign_in.methods', 'password_and_second_step' FROM unnest(ARRAY['a', 'b']) AS o;
    -- The agents module: per organization an agent `ga`, `gb` with a credential and a suspension, per workspace its
    -- limits, a proposal and a context item.
    INSERT INTO principals (org_id, id, kind, name, name_key)
    SELECT tap_tests.id(o), tap_tests.id('g' || o), 'agent', 'g' || o, 'g' || o FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO agents (org_id, id, name_key, owner_id, purpose, created_by)
    SELECT tap_tests.id(o), tap_tests.id('g' || o), 'fixture', tap_tests.id('p' || o), 'x', tap_tests.id('p' || o)
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO agent_credentials (org_id, id, agent_id, client_id, secret_hash, created_by, expires_at)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id('g' || o), o, sha256('s'), tap_tests.id('p' || o), now()
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO agent_suspensions (org_id, id, agent_id, cause, suspended_as, suspended_by, tokens_end_at)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id('g' || o), 'request', 'owner', tap_tests.id('p' || o), now()
    FROM unnest(ARRAY['a', 'b']) AS o;
    INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, set_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('g' || o), tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target,
                           object_type, object_id, verb, payload, payload_sha256, payload_bytes, expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'api', tap_tests.id('g' || o), w, 'mcp', 'x', 'x',
           'job', 'x', 'MANAGE', '{}', sha256('{}'), 2, now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO context_items (org_id, workspace_id, id, kind, name, name_key, document, source, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'term', w, w, '{}', 'glossary', tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('p' || o), tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO member_preferences (org_id, workspace_id, principal_id, key, value)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('p' || o), 'onboarding.dismissed', 'true'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO maintenance_policies (org_id, workspace_id, id, expiry_keep_days)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 30
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('p' || o), 'person'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'workspace', 'x', 'CREATE', 'compute',
           tap_tests.id('p' || o), tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id)
    SELECT tap_tests.id(o), tap_tests.id(w), 'workspace', 'x'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO workspace_permission_versions (org_id, workspace_id)
    SELECT tap_tests.id(o), tap_tests.id(w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('p' || o), 'admin', tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The dashboards module's tables: a saved query, a dashboard and a kept version per workspace.
    INSERT INTO saved_queries (org_id, workspace_id, id, name, document, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'x', '{}', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO dashboards (org_id, workspace_id, id, name, document, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'x', '{}', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author)
    SELECT tap_tests.id(o), tap_tests.id(w), 'dashboard', gen_random_uuid(), 1, '{}', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- An alert with its state and one evaluation per workspace.
    INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, query_version, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'x', '{}', gen_random_uuid(), gen_random_uuid(), '{}',
           1, gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO alert_states (org_id, workspace_id, alert_id)
    SELECT org_id, workspace_id, id FROM alerts;
    INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, started_at, ended_at)
    SELECT org_id, workspace_id, id, gen_random_uuid(), 1, 'ok', now(), now() FROM alerts;
    -- The sandbox manager's tables: a sandbox and an open interval per workspace.
    INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, cpu_millis,
                           memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'session', gen_random_uuid(), '{}', 1, 1, 1, '{}',
           now(), now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO sandbox_intervals (org_id, workspace_id, sandbox_id, profile, cpu_millis, memory_bytes, disk_bytes,
                                   started_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'session', 1, 1, 1, now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, position,
                                   owner_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(w), 'x', 'x', 'https://x', '{run.finished}', 'env:X', 0,
           tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, duration_ms)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id(w), gen_random_uuid(), 1, 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO workspace_settings (org_id, workspace_id, key, value)
    SELECT tap_tests.id(o), tap_tests.id(w), 'run_code', 'off'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('p' || o), 'job', 'x', ARRAY['READ']
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'pii', 'pii', tap_tests.id('p' || o),
           tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by)
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'catalog', 'x', owner_id FROM tags;
INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by)
SELECT org_id, workspace_id, gen_random_uuid(), id, 'mask', 'NULL', owner_id FROM tags;
    INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, certified_by)
    SELECT tap_tests.id(o), tap_tests.id(w), 'table', 'x', 'certified', 'n', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), w, tap_tests.id('p' || o), 'c', now() + interval '5 minutes'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO sample_installs (org_id, workspace_id, state, operation_id, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), 'installing', gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    -- The project deployments: per workspace a project with a shared target, its plan and its deployment of one
    -- resource. For the counted deletes also what nothing references: the blob of 4 bytes, the project and the target
    -- name `lone`, and the person's own target.
    INSERT INTO project_storage (org_id, workspace_id)
    SELECT tap_tests.id(o), tap_tests.id(w)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size)
    SELECT tap_tests.id(o), tap_tests.id(w), sha256(convert_to(k.t, 'UTF8')), convert_to(k.t, 'UTF8'), octet_length(k.t)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w),
         (VALUES ('tar'), ('set'), ('lone')) AS k (t);
    INSERT INTO project_suffixes (org_id, workspace_id, person_id, suffix)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('p' || o), 'p'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'sales', tap_tests.id('p' || o), sha256('tar')
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO projects (org_id, workspace_id, id, name, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), k.id, k.n, tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w),
         LATERAL (VALUES (tap_tests.id('pj_' || w), 'sales'), (gen_random_uuid(), 'lone')) AS k (id, n);
    INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), k.id, tap_tests.id('pj_' || w), k.n, k.own, tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w),
         LATERAL (VALUES (tap_tests.id('tn_' || w), 'staging', false), (gen_random_uuid(), 'dev', true),
                         (gen_random_uuid(), 'lone', false)) AS k (id, n, own);
    INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pt_' || w), tap_tests.id('tn_' || w), false,
           tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, person_id, owner_id)
    SELECT n.org_id, n.workspace_id, gen_random_uuid(), n.id, true, n.created_by, n.created_by
    FROM project_target_names AS n WHERE n.per_person;
    INSERT INTO project_deployments (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, deployed_by)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pd_' || w), tap_tests.id('pt_' || w), sha256('tar'),
           sha256('set'), tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO project_plans (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, changes, drift, made_by,
                               expires_at)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('pt_' || w), sha256('tar'), sha256('set'),
           '[]', '[]', tap_tests.id('p' || o), now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO project_deployment_resources (org_id, workspace_id, deployment_id, address, turn, action, seen_version,
                                              drift)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('pd_' || w), 'job/load', 0, 'create', '', '[]'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, hold, applied)
    SELECT tap_tests.id(o), tap_tests.id(w), 'job', gen_random_uuid(), tap_tests.id('pt_' || w), 'job/load', 'declared', '{}'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO notebook_sessions (org_id, workspace_id, id, person_id, file_id, compute_id)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), tap_tests.id('p' || o), gen_random_uuid(), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO notebook_kernels (org_id, workspace_id, id, session_id, file_id, person_id, language, kernel_no)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), tap_tests.id('p' || o),
           'python', 1
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO notebook_presence (org_id, workspace_id, file_id)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO notebook_snapshots (org_id, workspace_id, file_id, object, file_version, written_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), 'o', gen_random_uuid(), tap_tests.id('p' || o)
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('gc_' || w), tap_tests.id('p' || o), 'https://git.example/r',
           'main', 'r', gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind, state, ended_at)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('go_' || w), tap_tests.id('gc_' || w), 'clone', 'done', now()
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO git_operation_paths (org_id, workspace_id, operation_id, path)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('go_' || w), 'a.py'
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('gc_' || w), 1, 'a.py', 1, sha256('a')
    FROM (VALUES ('a', 'wa'), ('a', 'wa2'), ('b', 'wb')) AS f (o, w);
    INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema)
    SELECT tap_tests.id(o), gen_random_uuid(), tap_tests.id(w), 'x.made', 'x', gen_random_uuid(), 1, '{}', '{}', 1
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    -- One row of each records table per organization (in workspace `wa` or `wb` for a workspace table).
    INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, state,
                               seq, ended_by)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'ses-1', 'q-1', now(), 'mem-1', 'finished', 3, 'engine'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO query_errors (org_id, workspace_id, compute_id, session_id, query_id, owner_principal, error_message)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'ses-1', 'q-1', gen_random_uuid(), 'refused'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'ses-1', 'q-2', 'mem-1', 'running', 2
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position)
    SELECT tap_tests.id(o), 'cmp-1', 'mem-1', 'events', '{"line": 7}' FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO ingest_gaps (org_id, compute_id, member_id, stream, generation)
    SELECT tap_tests.id(o), 'cmp-1', 'mem-1', 'events', 3 FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'mem-1', '2026-12-13 10:00Z', '{}'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, compute_size,
                             billable, attribution, quantity_us)
    SELECT tap_tests.id(o), tap_tests.id(w), '2026-12-13 10:00Z', 'cmp-1', 'c', 'mem-1', 'small', true, 'idle', 1
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, quantity_us,
                                final_us)
    SELECT tap_tests.id(o), tap_tests.id(w), 'workspace', '', '2026-12-13', 'small', 4, 1, 1
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted)
    SELECT tap_tests.id(o), tap_tests.id(w), '2026-12-01', 'project', 'apollo', 'client', true
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO usage_late_records (org_id, workspace_id, compute_id, session_id, query_id, ended_at)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 's', 'q', '2026-12-13 10:00Z'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, forecast,
                         anomaly, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), name, 'workspace', '', 'core_hours', 100, '{80}',
           true, true, gen_random_uuid()
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w), (VALUES ('all'), ('spare')) AS n (name);
    INSERT INTO budget_alerts (org_id, workspace_id, budget_id, month, kind, level)
    SELECT org_id, workspace_id, id, '2026-12-01', 'threshold', '80' FROM budgets;
    INSERT INTO budget_stops (org_id, workspace_id, budget_id, month, spent, amount, include_jobs, dimension, value)
    SELECT org_id, workspace_id, id, '2026-12-01', 1, amount, include_jobs, dimension, value
    FROM budgets WHERE name = 'all';
    INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, history_order,
                                 cause, rule, rules_version, facts)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'ses-1', 'q-1', now(), 1, 'unknown', 'none', 1, '{}'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at)
    SELECT tap_tests.id(o), tap_tests.id(w), 'cmp-1', 'ses-1', 'q-1', now(), now()
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO query_diagnoses_first_pass (org_id, workspace_id)
    SELECT tap_tests.id(o), tap_tests.id(w) FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, source_node,
                                source_kind, target_node, target_kind, principal_id, principal_kind, is_copy)
    SELECT tap_tests.id(o), tap_tests.id(w), gen_random_uuid(), now(), date_trunc('day', now(), 'UTC'), 'ingest',
           'ingest', 'k', 'path:a', 'path', 'path:b', 'path', 'p-1', 'service', false
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, target_kind,
                               first_seen_at, last_seen_at, event_count, last_event_id, last_principal_id)
    SELECT tap_tests.id(o), tap_tests.id(w), 'path:a', 'path:b', 'ingest', 'path', 'path', now(), now(), 1,
           gen_random_uuid(), 'p-1'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind)
    SELECT tap_tests.id(o), tap_tests.id(w), tap_tests.id('vw_' || w), 1, 'path:a', 'path'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO alert_rules (org_id, workspace_id, id, name, kind, params, created_by)
    SELECT tap_tests.id(o), tap_tests.id(w), 'alr_00000000000000000000000001', 'r', 'query_long',
           '{"seconds": 600}', 'p-1'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO alert_rule_state (org_id, workspace_id, rule_id)
    SELECT tap_tests.id(o), tap_tests.id(w), 'alr_00000000000000000000000001'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, subject_id,
                              figures)
    SELECT tap_tests.id(o), tap_tests.id(w), 'alr_00000000000000000000000001', 'r', 'query_long', now(), 'query',
           'cmp-1/ses-1/q-1', '{}'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO agent_activity (org_id, workspace_id, event_time, call_id, principal_id, principal_kind, surface,
                                tool, tool_class, vocabulary_version, inputs_redacted, outcome, latency_ms, support_id)
    SELECT tap_tests.id(o), tap_tests.id(w), now(), 'c-1', 'p', 'agent', 'platform_mcp', 'server_status', 'read', 'v1',
           '{}', 'ok', 1, 's'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome)
    SELECT tap_tests.id(o), tap_tests.id(w), now(), gen_random_uuid(), 'platform', 'job.create', 'allowed'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO org_audit_records (org_id, at, id, source, action, outcome)
    SELECT tap_tests.id(o), now(), gen_random_uuid(), 'platform', 'workspace.create', 'allowed'
    FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO audit_denial_counts (org_id, workspace_id, key_hash, minute, key_level, name)
    SELECT tap_tests.id(o), tap_tests.id(w), sha256('n'::bytea), date_trunc('minute', now()), 'workspace_name', 'ws'
    FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO org_audit_denial_counts (org_id, key_hash, minute, key_level, principal_id)
    SELECT tap_tests.id(o), sha256('p'::bytea), date_trunc('minute', now()), 'principal', 'p-1'
    FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by)
    SELECT tap_tests.id(o), tap_tests.id(w), 'history', 30, 'p-1' FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
    INSERT INTO org_retention_settings (org_id, class, days, set_by)
    SELECT tap_tests.id(o), 'audit', 90, 'p-1' FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO legal_holds (org_id, id, reason, set_by)
    SELECT tap_tests.id(o), gen_random_uuid(), 'case', 'p-1' FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO org_audit_exports (org_id, target, position)
    SELECT tap_tests.id(o), 'iceberg', 1 FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO vended_keys (org_id, at, key_id, principal_id, object_id, mode, prefix, expires_at, support_id)
    SELECT tap_tests.id(o), now(), gen_random_uuid(), 'usr_1', 'vol_1', 'read', 'o/x/', now() + interval '1 minute', 's'
    FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO audit_digests (org_id, holder, day, row_count, sha256)
    SELECT tap_tests.id(o), 'org', date '2026-01-01', 0, sha256('') FROM (VALUES ('a'), ('b')) AS f (o);
    INSERT INTO system_exports (org_id, workspace_id, table_name, position)
    SELECT tap_tests.id(o), tap_tests.id(w), 'query_history', 1 FROM (VALUES ('a', 'wa'), ('b', 'wb')) AS f (o, w);
END
$fn$;

-- Runs `stmt` as `role` with the two tenancy settings (`NULL`: not set at all) and answers `rows <n>` (the rows it
-- read or changed) or `error <SQLSTATE>`. Everything it did is undone: the block always ends in an error.
CREATE FUNCTION tap_tests.probe(role name, org text, ws text, stmt text) RETURNS text LANGUAGE plpgsql AS $fn$
DECLARE
    n bigint;
BEGIN
    BEGIN
        IF org IS NOT NULL THEN
            PERFORM set_config('krishiv.org_id', org, true);
        END IF;
        IF ws IS NOT NULL THEN
            PERFORM set_config('krishiv.workspace_id', ws, true);
        END IF;
        PERFORM set_config('role', role, true);
        EXECUTE stmt;
        GET DIAGNOSTICS n = ROW_COUNT;
        RAISE EXCEPTION USING ERRCODE = 'KT001', MESSAGE = n::text;
    EXCEPTION
        WHEN SQLSTATE 'KT001' THEN
            RETURN 'rows ' || SQLERRM;
        WHEN OTHERS THEN
            RETURN 'error ' || SQLSTATE;
    END;
END
$fn$;

-- A statement over one table: `{t}` the table, `{c}` its tenancy column, `{a}`, `{b}`, `{wa}`, `{wa2}` the
-- fixture's ids as literals.
CREATE FUNCTION tap_tests.stmt(template text, tbl text, col text) RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
    SELECT replace(replace(replace(replace(replace(replace(template,
        '{t}', quote_ident(tbl)), '{c}', quote_ident(col)),
        '{a}', quote_literal(tap_tests.id('a'))), '{b}', quote_literal(tap_tests.id('b'))),
        '{wa}', quote_literal(tap_tests.id('wa'))), '{wa2}', quote_literal(tap_tests.id('wa2')))
$fn$;

-- The wall of one tenant table. Organization kind: organization `a`'s transaction reads and changes `a`'s rows only.
-- Workspace kind: workspace `wa`'s transaction reads and changes the rows of `wa` only, and neither `wa2` (another
-- workspace of `a`) nor `a`'s root sees them.
CREATE FUNCTION tap_tests.wall(tbl text, col text, kind text, insert_row text, set_clause text, fresh_org boolean,
                               xorg_delete text, positioned boolean DEFAULT false, content text DEFAULT NULL)
RETURNS SETOF text LANGUAGE plpgsql AS $fn$
DECLARE
    app constant name := 'krishiv_platform_app';
    ws_kind constant boolean := kind = 'workspace';
    a constant text := tap_tests.id('a')::text;
    -- The scope a probe runs in: organization `a` (and workspace `wa` for a workspace table).
    own_ws constant text := CASE WHEN ws_kind THEN tap_tests.id('wa')::text END;
    -- The rows of that scope, and the rows of organization `b`, as the superuser counts them.
    mine constant text := CASE WHEN ws_kind THEN '{c} = {a} AND workspace_id = {wa}' ELSE '{c} = {a}' END;
    own_rows bigint;
    b_rows bigint;
    own_free bigint;
    b_free bigint;
    both_rows bigint;
    insert_org text;
    other_insert text;
    ref text := 'tap_ref_' || tbl;
    want_qual text;
    -- What the application role's update or delete answers: a positioned table grants it neither.
    own_write text;
    -- The tables the migration owner reads for the partition drop (AU-T8; the testkit's `OWNER_READ`): one more
    -- policy, the owner's select-only `owner_read`.
    owner_read constant boolean := tbl = ANY (ARRAY['compute_report_tokens', 'computes', 'legal_holds',
                                                    'org_audit_exports',
                                                    'org_retention_settings', 'organizations',
                                                    'retention_settings', 'system_exports', 'vended_keys']);
    no_write text := CASE WHEN positioned THEN 'error 42501' ELSE 'rows 0' END;
    -- The table `query_history_rewrite()` writes (AU-T2; the testkit's `OWNER_POLICIES`): the owner's three.
    owner_write constant boolean := tbl = 'query_history';
    p text;
    -- The tables whose rows the application role keeps (the testkit's `APP_KEEPS`): it may update the columns of
    -- `set_clause` and delete nothing.
    -- A table the application role may not delete from at all (`org_keys`) refuses every delete likewise.
    kept boolean := positioned OR tbl = ANY (ARRAY['vended_keys'])
                    OR NOT has_table_privilege('krishiv_platform_app', tbl, 'DELETE');
    no_delete text := CASE WHEN kept THEN 'error 42501' ELSE 'rows 0' END;
BEGIN
    EXECUTE tap_tests.stmt('SELECT count(*) FROM {t} WHERE ' || mine, tbl, col) INTO own_rows;
    EXECUTE tap_tests.stmt('SELECT count(*) FROM {t} WHERE {c} = {b}', tbl, col) INTO b_rows;
    EXECUTE tap_tests.stmt('SELECT count(*) FROM {t} WHERE {c} IN ({a}, {b})', tbl, col) INTO both_rows;
    RETURN NEXT ok(own_rows > 0 AND b_rows > 0, tbl || ': the fixture has rows of both organizations');

    -- The policies are `tenancy_apply`'s, word for word: the same text as a copy of the table made with it now.
    RETURN NEXT ok((SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid = tbl::regclass),
                   tbl || ': row security enabled and forced');
    own_write := CASE WHEN positioned THEN 'error 42501' ELSE 'rows ' || own_rows END;
    IF positioned AND owner_write THEN
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'position_read', 'position_stamp',
                                                      'owner_select', 'owner_delete', 'owner_insert'],
                                 tbl || ': exactly the two policies, the position role''s pair and the owner''s three');
        FOREACH p IN ARRAY ARRAY['owner_select', 'owner_delete', 'owner_insert'] LOOP
            RETURN NEXT policy_roles_are('public', tbl, p, ARRAY['krishiv_platform_owner'],
                                         tbl || ': ' || p || ' is the migration owner''s only');
        END LOOP;
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_select', 'SELECT', tbl || ': owner_select only reads');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_delete', 'DELETE', tbl || ': owner_delete only deletes');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_insert', 'INSERT', tbl || ': owner_insert only inserts');
        RETURN NEXT is((SELECT array_agg(coalesce(qual, with_check) ORDER BY policyname) FROM pg_policies
                        WHERE tablename = tbl AND policyname LIKE 'owner\_%'),
                       (SELECT array_fill(qual, ARRAY[3]) FROM pg_policies
                        WHERE tablename = tbl AND policyname = 'tenancy'),
                       tbl || ': the owner''s three reach the holder''s rows only, tenancy''s expression');
    END IF;
    IF positioned THEN
        IF NOT owner_write THEN
            RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'position_read', 'position_stamp'],
                                     tbl || ': exactly the two policies and the position role''s pair');
        END IF;
        RETURN NEXT policy_roles_are('public', tbl, 'position_read', ARRAY['krishiv_platform_position'],
                                     tbl || ': position_read is the position role''s only');
        RETURN NEXT policy_roles_are('public', tbl, 'position_stamp', ARRAY['krishiv_platform_position'],
                                     tbl || ': position_stamp is the position role''s only');
        RETURN NEXT policy_cmd_is('public', tbl, 'position_read', 'SELECT', tbl || ': position_read only reads');
        RETURN NEXT policy_cmd_is('public', tbl, 'position_stamp', 'UPDATE', tbl || ': position_stamp only updates');
    ELSIF owner_read THEN
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'owner_read'],
                                 tbl || ': exactly the two policies and the owner''s read');
        RETURN NEXT policy_roles_are('public', tbl, 'owner_read', ARRAY['krishiv_platform_owner'],
                                     tbl || ': owner_read is the migration owner''s only');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_read', 'SELECT', tbl || ': owner_read only reads');
    ELSIF tbl = 'usage_late_records' THEN
        -- The trigger on `query_history` inserts as the owner, whichever role writes the history (CO-1).
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'owner_insert'],
                                 tbl || ': exactly the two policies and the owner''s insert');
        RETURN NEXT policy_roles_are('public', tbl, 'owner_insert', ARRAY['krishiv_platform_owner'],
                                     tbl || ': owner_insert is the migration owner''s only');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_insert', 'INSERT', tbl || ': owner_insert only inserts');
        RETURN NEXT is((SELECT with_check FROM pg_policies WHERE tablename = tbl AND policyname = 'owner_insert'),
                       (SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'tenancy'),
                       tbl || ': owner_insert reaches the holder''s rows only, tenancy''s expression');
    ELSIF tbl = 'query_live' THEN
        -- The table `query_history_end()` reads (AU-T2; the testkit's `OWNER_POLICIES`): the owner's select only.
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'owner_select'],
                                 tbl || ': exactly the two policies and the owner''s select');
        RETURN NEXT policy_roles_are('public', tbl, 'owner_select', ARRAY['krishiv_platform_owner'],
                                     tbl || ': owner_select is the migration owner''s only');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_select', 'SELECT', tbl || ': owner_select only reads');
        RETURN NEXT is((SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'owner_select'),
                       (SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'tenancy'),
                       tbl || ': owner_select reaches the holder''s rows only, tenancy''s expression');
    ELSIF tbl = 'query_diagnoses_due' THEN
        -- The table `query_history_end()` and `query_history_rewrite()` queue into (OP-1 piece 6; the testkit's
        -- `OWNER_POLICIES`): the owner's insert only.
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'owner_insert'],
                                 tbl || ': exactly the two policies and the owner''s insert');
        RETURN NEXT policy_roles_are('public', tbl, 'owner_insert', ARRAY['krishiv_platform_owner'],
                                     tbl || ': owner_insert is the migration owner''s only');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_insert', 'INSERT', tbl || ': owner_insert only inserts');
        RETURN NEXT is((SELECT with_check FROM pg_policies WHERE tablename = tbl AND policyname = 'owner_insert'),
                       (SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'tenancy'),
                       tbl || ': owner_insert reaches the holder''s rows only, tenancy''s expression');
    ELSIF tbl = 'grants' THEN
        -- A grant with an end (ID1-e; the testkit's `RESTRICTIVE_POLICIES` and `OWNER_POLICIES`).
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org', 'unexpired', 'owner_select',
                                                      'owner_delete'],
                                 tbl || ': exactly the two policies, the end''s and the owner''s two');
        RETURN NEXT policy_roles_are('public', tbl, 'unexpired', ARRAY['krishiv_platform_app'],
                                     tbl || ': unexpired binds the application role');
        RETURN NEXT policy_cmd_is('public', tbl, 'unexpired', 'SELECT', tbl || ': unexpired covers reads');
        RETURN NEXT is((SELECT permissive || ' ' || qual FROM pg_policies
                        WHERE tablename = tbl AND policyname = 'unexpired'),
                       'RESTRICTIVE ((expires_at IS NULL) OR (expires_at > statement_timestamp()))',
                       tbl || ': unexpired only narrows, to the rows without an end or before it');
        FOREACH p IN ARRAY ARRAY['owner_select', 'owner_delete'] LOOP
            RETURN NEXT policy_roles_are('public', tbl, p, ARRAY['krishiv_platform_owner'],
                                         tbl || ': ' || p || ' is the migration owner''s only');
            RETURN NEXT is((SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = p),
                           '((org_id = (NULLIF(current_setting(''krishiv.org_id''::text, true), ''''::text))::uuid) '
                           'AND (expires_at <= statement_timestamp()))',
                           tbl || ': ' || p || ' reaches lapsed rows of the holder''s organization only');
        END LOOP;
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_select', 'SELECT', tbl || ': owner_select only reads');
        RETURN NEXT policy_cmd_is('public', tbl, 'owner_delete', 'DELETE', tbl || ': owner_delete only deletes');
    ELSE
        RETURN NEXT policies_are('public', tbl, ARRAY['tenancy', 'cross_org'], tbl || ': exactly the two policies');
    END IF;
    RETURN NEXT policy_roles_are('public', tbl, 'tenancy', ARRAY['krishiv_platform_app', 'krishiv_platform_xorg'],
                                 tbl || ': tenancy is the application and cross-organization roles''');
    RETURN NEXT policy_roles_are('public', tbl, 'cross_org', ARRAY['krishiv_platform_xorg'],
                                 tbl || ': cross_org is the cross-organization role''s only');
    RETURN NEXT policy_cmd_is('public', tbl, 'tenancy', 'ALL', tbl || ': tenancy covers every command');
    -- Amendment A1: the cross-organization role's own policy reads only, and only with no holder set.
    RETURN NEXT policy_cmd_is('public', tbl, 'cross_org', 'SELECT', tbl || ': cross_org is select-only');
    RETURN NEXT is((SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'cross_org'),
                   '(NULLIF(current_setting(''krishiv.org_id''::text, true), ''''::text) IS NULL)',
                   tbl || ': cross_org applies only with no holder set');
    EXECUTE format('CREATE TABLE %I (LIKE %I)', ref, tbl);
    PERFORM tenancy_apply(ref::regclass, kind, col::name);
    SELECT qual INTO want_qual FROM pg_policies WHERE tablename = ref AND policyname = 'tenancy';
    RETURN NEXT is((SELECT qual FROM pg_policies WHERE tablename = tbl AND policyname = 'tenancy'), want_qual,
                   tbl || ': tenancy''s USING is tenancy_apply''s');
    RETURN NEXT is((SELECT with_check FROM pg_policies WHERE tablename = tbl AND policyname = 'tenancy'), want_qual,
                   tbl || ': tenancy''s WITH CHECK is its USING');
    EXECUTE format('DROP TABLE %I', ref);

    -- Reads.
    RETURN NEXT is(tap_tests.probe(app, a, own_ws, tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                   'rows ' || own_rows, tbl || ': the scope sees its own rows and no other');
    RETURN NEXT is(tap_tests.probe(app, a, own_ws, tap_tests.stmt('SELECT 1 FROM {t} WHERE {c} = {b}', tbl, col)),
                   'rows 0', tbl || ': organization a sees none of b''s rows');
    RETURN NEXT is(tap_tests.probe(app, NULL, NULL, tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                   'rows 0', tbl || ': a cleared setting sees nothing');
    RETURN NEXT is(tap_tests.probe(app, '', '', tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                   'rows 0', tbl || ': empty settings see nothing');
    IF ws_kind THEN
        RETURN NEXT is(tap_tests.probe(app, a, tap_tests.id('wa2')::text,
                                       tap_tests.stmt('SELECT 1 FROM {t} WHERE workspace_id = {wa}', tbl, col)),
                       'rows 0', tbl || ': another workspace of a sees none of wa''s rows');
        RETURN NEXT is(tap_tests.probe(app, a, NULL, tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                       'rows 0', tbl || ': a''s root sees no workspace row');
    END IF;

    -- Writes.
    RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                   tap_tests.stmt('UPDATE {t} SET ' || set_clause || ' WHERE ' || mine, tbl, col)),
                   own_write, tbl || CASE WHEN positioned THEN ': the scope updates none of its own rows (the relay '
                                                                'stamps them)'
                                          ELSE ': the scope updates its own rows' END);
    RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                   tap_tests.stmt('UPDATE {t} SET ' || set_clause || ' WHERE {c} = {b}', tbl, col)),
                   no_write, tbl || ': organization a updates none of b''s rows');
    RETURN NEXT is(tap_tests.probe(app, a, own_ws, tap_tests.stmt('DELETE FROM {t} WHERE {c} = {b}', tbl, col)),
                   no_delete, tbl || ': organization a deletes none of b''s rows');
    RETURN NEXT is(tap_tests.probe(app, NULL, NULL, tap_tests.stmt('DELETE FROM {t}', tbl, col)),
                   no_delete, tbl || ': a cleared setting deletes nothing');
    IF kept THEN
        RETURN NEXT is(tap_tests.probe(app, a, own_ws, tap_tests.stmt('DELETE FROM {t} WHERE ' || mine, tbl, col)),
                       'error 42501', tbl || ': the scope deletes none of its own rows');
    END IF;
    RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                   tap_tests.stmt('UPDATE {t} SET {c} = {b} WHERE ' || mine, tbl, col)),
                   'error 42501', tbl || ': organization a cannot move its row to b');
    IF ws_kind THEN
        RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                       tap_tests.stmt('UPDATE {t} SET workspace_id = {wa2} WHERE ' || mine, tbl, col)),
                       'error 42501', tbl || ': workspace wa cannot move its row to wa2');
    END IF;

    -- Inserts: the own scope's row goes in (so the refusals below are the wall's, not another constraint's).
    insert_org := CASE WHEN fresh_org THEN tap_tests.id('fresh')::text ELSE a END;
    other_insert := CASE WHEN fresh_org THEN tap_tests.id('fresh')::text ELSE tap_tests.id('b')::text END;
    RETURN NEXT is(tap_tests.probe(app, insert_org, own_ws,
                                   replace(replace(insert_row, '{org}', quote_literal(insert_org)),
                                           '{ws}', coalesce(quote_literal(own_ws), 'NULL'))),
                   'rows 1', tbl || ': the scope inserts its own row');
    RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                   replace(replace(insert_row, '{org}', quote_literal(other_insert)),
                                           '{ws}', coalesce(quote_literal(own_ws), 'NULL'))),
                   'error 42501', tbl || ': organization a cannot insert a row of another organization');
    RETURN NEXT is(tap_tests.probe(app, NULL, NULL,
                                   replace(replace(insert_row, '{org}', quote_literal(insert_org)),
                                           '{ws}', coalesce(quote_literal(own_ws), 'NULL'))),
                   'error 42501', tbl || ': a cleared setting inserts nothing');
    IF ws_kind THEN
        RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                       replace(replace(insert_row, '{org}', quote_literal(a)),
                                               '{ws}', quote_literal(tap_tests.id('wa2')::text))),
                       'error 42501', tbl || ': workspace wa cannot insert a row of wa2');
    END IF;

    -- The other roles: the cross-organization role sees both organizations with no holder set and only the holder's
    -- rows with one, the other two nothing.
    RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', NULL, NULL,
                                   tap_tests.stmt('SELECT 1 FROM {t} WHERE {c} IN ({a}, {b})', tbl, col)),
                   'rows ' || both_rows,
                   tbl || ': the cross-organization role sees both organizations with no holder');
    RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', a, own_ws, tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                   'rows ' || own_rows, tbl || ': with a holder the cross-organization role sees the holder''s rows only');
    -- The delete probes run on tables the role may delete from. On a table that other fixture rows reference with
    -- no cascade, the holder's delete takes the filter `xorg_delete` (rows nothing references; both organizations
    -- have such rows), so the probe still counts what it deleted.
    IF has_table_privilege('krishiv_platform_xorg', tbl, 'DELETE') THEN
        RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', NULL, NULL, tap_tests.stmt('DELETE FROM {t}', tbl, col)),
                       'rows 0', tbl || ': with no holder the cross-organization role deletes nothing');
        IF xorg_delete IS NULL THEN
            RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', a, own_ws,
                                           tap_tests.stmt('DELETE FROM {t}', tbl, col)),
                           'rows ' || own_rows, tbl || ': with a holder it deletes the holder''s rows only');
        ELSE
            EXECUTE tap_tests.stmt('SELECT count(*) FROM {t} WHERE (' || mine || ') AND (' || xorg_delete || ')',
                                   tbl, col) INTO own_free;
            EXECUTE tap_tests.stmt('SELECT count(*) FROM {t} WHERE {c} = {b} AND (' || xorg_delete || ')', tbl, col)
                INTO b_free;
            RETURN NEXT ok(own_free > 0 AND b_free > 0,
                           tbl || ': the fixture has unreferenced rows of both organizations');
            RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', a, own_ws,
                                           tap_tests.stmt('DELETE FROM {t} WHERE ' || xorg_delete, tbl, col)),
                           'rows ' || own_free, tbl || ': with a holder it deletes the holder''s rows only');
        END IF;
    END IF;
    RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', a, own_ws,
                                   replace(replace(insert_row, '{org}', quote_literal(a)),
                                           '{ws}', coalesce(quote_literal(own_ws), 'NULL'))),
                   CASE WHEN has_any_column_privilege('krishiv_platform_xorg', tbl, 'INSERT') THEN 'rows 1'
                        ELSE 'error 42501' END,
                   tbl || CASE WHEN has_any_column_privilege('krishiv_platform_xorg', tbl, 'INSERT')
                               THEN ': with a holder the cross-organization role inserts the holder''s row (a named '
                                    'grant, XORG_GRANTS)'
                               ELSE ': the cross-organization role inserts nothing (no grant)' END);
    IF has_any_column_privilege('krishiv_platform_xorg', tbl, 'INSERT') THEN
        RETURN NEXT is(tap_tests.probe('krishiv_platform_xorg', NULL, NULL,
                                       replace(replace(insert_row, '{org}', quote_literal(a)),
                                               '{ws}', coalesce(quote_literal(own_ws), 'NULL'))),
                       'error 42501', tbl || ': with no holder the cross-organization role inserts nothing');
    END IF;
    RETURN NEXT is(tap_tests.probe('krishiv_platform_housekeeping', a, own_ws,
                                   tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                   'error 42501', tbl || ': the housekeeping role reads nothing');
    IF positioned THEN
        RETURN NEXT is(tap_tests.probe('krishiv_platform_position', NULL, NULL,
                                       tap_tests.stmt('SELECT position FROM {t} WHERE {c} IN ({a}, {b})', tbl, col)),
                       'rows ' || both_rows, tbl || ': the position role reads the positions of both organizations');
        RETURN NEXT is(tap_tests.probe('krishiv_platform_position', NULL, NULL,
                                       tap_tests.stmt('SELECT ' || quote_ident(content) || ' FROM {t}', tbl, col)),
                       'error 42501', tbl || ': the position role reads no content');
        RETURN NEXT is(tap_tests.probe('krishiv_platform_position', NULL, NULL,
                                       tap_tests.stmt('UPDATE {t} SET position = 1, positioned_at = now() '
                                                      'WHERE {c} IN ({a}, {b}) AND position IS NULL', tbl, col)),
                       'rows ' || both_rows, tbl || ': the position role stamps an unstamped row');
        RETURN NEXT is(tap_tests.probe('krishiv_platform_position', NULL, NULL,
                                       tap_tests.stmt('UPDATE {t} SET ' || set_clause, tbl, col)),
                       'error 42501', tbl || ': the position role changes no content');
        RETURN NEXT is(tap_tests.probe(app, a, own_ws,
                                       tap_tests.stmt('UPDATE {t} SET position = 1, positioned_at = now() '
                                                      'WHERE ' || mine, tbl, col)),
                       'error 42501', tbl || ': the application role stamps nothing');
    ELSE
        RETURN NEXT is(tap_tests.probe('krishiv_platform_position', a, own_ws,
                                       tap_tests.stmt('SELECT 1 FROM {t}', tbl, col)),
                       'error 42501', tbl || ': the position role reads nothing');
    END IF;
END
$fn$;

-- Every table of schema `public` that is not install-wide (the testkit's list, passed in by the runner) is a row of
-- `tenant_tables()`, and every row is a table.
CREATE FUNCTION tap_tests.test_every_tenant_table_is_listed() RETURNS SETOF text LANGUAGE sql AS $fn$
    SELECT set_eq(
        $q$SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition
             AND c.relname <> ALL (string_to_array(current_setting('krishiv_test.install_wide'), ','))$q$,
        'SELECT tbl FROM tap_tests.tenant_tables()',
        'the tenant tables are exactly the listed ones'
    )
$fn$;

CREATE FUNCTION tap_tests.test_the_wall_of_every_listed_table() RETURNS SETOF text LANGUAGE plpgsql AS $fn$
DECLARE
    t record;
BEGIN
    FOR t IN SELECT * FROM tap_tests.tenant_tables() LOOP
        RETURN QUERY SELECT * FROM tap_tests.wall(t.tbl, t.col, t.kind, t.insert_row, t.set_clause, t.fresh_org,
                                                  t.xorg_delete, t.positioned, t.content);
    END LOOP;
END
$fn$;

-- A minimal workspace table made here with `tenancy_apply` holds the workspace branch of the battery to the same
-- standard whatever the real workspace tables (`catalogs`, the first) carry beside the tenancy columns.
CREATE FUNCTION tap_tests.test_the_wall_of_a_workspace_table() RETURNS SETOF text LANGUAGE plpgsql AS $fn$
BEGIN
    CREATE TABLE tap_probe_ws (
        org_id uuid NOT NULL,
        workspace_id uuid NOT NULL,
        id uuid NOT NULL DEFAULT gen_random_uuid(),
        name text NOT NULL,
        PRIMARY KEY (org_id, workspace_id, id),
        FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
    );
    PERFORM tenancy_apply('tap_probe_ws', 'workspace');
    INSERT INTO tap_probe_ws (org_id, workspace_id, name)
    VALUES (tap_tests.id('a'), tap_tests.id('wa'), 'wa'), (tap_tests.id('a'), tap_tests.id('wa2'), 'wa2'),
           (tap_tests.id('b'), tap_tests.id('wb'), 'wb');
    RETURN QUERY SELECT * FROM tap_tests.wall('tap_probe_ws', 'org_id', 'workspace',
        'INSERT INTO tap_probe_ws (org_id, workspace_id, name) VALUES ({org}, {ws}, ''x'')', 'name = ''renamed''',
        false, NULL);
END
$fn$;

-- The probe itself: a refused statement answers its SQLSTATE, and nothing a probe wrote is left.
CREATE FUNCTION tap_tests.test_a_probe_leaves_nothing() RETURNS SETOF text LANGUAGE plpgsql AS $fn$
BEGIN
    RETURN NEXT is(tap_tests.probe('krishiv_platform_app', tap_tests.id('a')::text, NULL,
                                   'UPDATE organizations SET name = ''probed'''),
                   'rows 1', 'the application role updates its organization');
    RETURN NEXT is((SELECT count(*) FROM organizations WHERE name = 'probed'), 0::bigint,
                   'the probe''s update was undone');
    RETURN NEXT is(current_user::text, session_user::text, 'the probe''s role was undone');
    RETURN NEXT is(coalesce(current_setting('krishiv.org_id', true), ''), '', 'the probe''s setting was undone');
    RETURN NEXT is(tap_tests.probe('krishiv_platform_app', NULL, NULL, 'SELECT 1/0'), 'error 22012',
                   'a failed statement answers its SQLSTATE');
END
$fn$;
