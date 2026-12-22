-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Metric views (catalog design note, T5 C5): the kind table of `metric_view` objects. The YAML is the definition;
-- `fields` is the read model of it that the engine sends with it. The object's version is `objects.version`.
SET lock_timeout = '5s';

CREATE TABLE metric_views (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    kind text NOT NULL DEFAULT 'metric_view' CHECK (kind = 'metric_view'),
    yaml text NOT NULL CHECK (octet_length(yaml) <= 262144),
    spec_version text NOT NULL CHECK (spec_version = '0.1'),
    source_type text NOT NULL CHECK (source_type IN ('asset', 'sql')),
    source_text text NOT NULL CHECK (octet_length(source_text) <= 65536),
    source_ids uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(source_ids) <= 100),
    resolved_in jsonb NOT NULL CHECK (jsonb_typeof(resolved_in) = 'object' AND octet_length(resolved_in::text) <= 16384),
    parse_options jsonb NOT NULL
        CHECK (jsonb_typeof(parse_options) = 'object' AND octet_length(parse_options::text) <= 16384),
    fields jsonb NOT NULL
        CHECK (coalesce(jsonb_typeof(fields -> 'dimensions'), '') = 'array'
               AND coalesce(jsonb_typeof(fields -> 'measures'), '') = 'array'
               AND octet_length(fields::text) <= 262144),
    schema_json jsonb NOT NULL CHECK (octet_length(schema_json::text) <= 262144),
    properties jsonb NOT NULL DEFAULT '{}'
        CHECK (jsonb_typeof(properties) = 'object' AND octet_length(properties::text) <= 65536),
    created_by_statement uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE
);
SELECT tenancy_apply('metric_views', 'workspace');
