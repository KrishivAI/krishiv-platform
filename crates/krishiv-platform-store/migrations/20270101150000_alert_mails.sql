-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The people an alert writes to, and the emails of its events. New tables only; an alert made before has no people.
SET lock_timeout = '5s';

-- Whom an alert writes to: people of the workspace, chosen in the alert. A row is a choice, not a right: whether the
-- person may still get the email is looked up when it is sent.
CREATE TABLE alert_recipients (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    alert_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    PRIMARY KEY (org_id, workspace_id, alert_id, principal_id),
    FOREIGN KEY (org_id, workspace_id, alert_id) REFERENCES alerts (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('alert_recipients', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id']);

-- One email to one person about one event: when it opened, and when it closed because its cause ended (`resolved`) or
-- because someone changed the alert (`changed`). It is written with the event's change and sent after it. No address
-- and no text is in it.
CREATE TABLE alert_mails (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    event_id bigint NOT NULL,
    principal_id uuid NOT NULL,
    change text NOT NULL CHECK (change IN ('opened', 'resolved', 'changed')),
    alert_id uuid NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'sent', 'failed', 'skipped')),
    attempts integer NOT NULL DEFAULT 0,
    -- When it is tried next; while a copy of `platformd` sends it, when that claim ends.
    next_at timestamptz NOT NULL DEFAULT now(),
    -- The claim that sends it now; only its holder writes what came of it.
    lease uuid,
    -- Why it failed, was skipped or is tried again: a word of the platform's, never the mail server's text.
    reason text CHECK (octet_length(reason) <= 64),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, event_id, principal_id, change),
    FOREIGN KEY (org_id, workspace_id, event_id) REFERENCES alert_events (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK (state = 'pending' OR lease IS NULL)
);
-- The loop's find step: which workspaces have an email that is due.
SELECT tenancy_apply('alert_mails', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id', 'state', 'next_at']);
CREATE INDEX alert_mails_due ON alert_mails (next_at) WHERE state = 'pending';
-- Whether a person has an email about a newer or an older event of the alert.
CREATE INDEX alert_mails_alert ON alert_mails (org_id, workspace_id, alert_id, principal_id, event_id);
