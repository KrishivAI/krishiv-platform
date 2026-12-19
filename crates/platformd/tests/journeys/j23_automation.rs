// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J23 Automation: a developer runs a workspace from code. A service identity, the generated SDK, a scheduled SQL job
//! with retries, a signed webhook, the Terraform provider and one deprecation, each step on a real `platformd serve`
//! over the shared stack. Checkpoint: Sat 01-02 (01-09 if JB-1 lands late).

use super::common::{Step, pending};

#[test]
#[ignore = "ID-1: service identities and their tokens (T3)"]
fn s01_a_service_identity_gets_a_token_the_api_accepts() -> Step {
    pending(
        "ID-1",
        "create a service identity, mint a token, call GET /api/v1/me with it",
    )
}

#[test]
#[ignore = "SD-1: the generated Python SDK"]
fn s02_the_python_sdk_lists_the_workspaces_with_that_token() -> Step {
    pending(
        "SD-1",
        "the SDK built from openapi.json lists workspaces; a bad token is the documented error",
    )
}

#[test]
#[ignore = "JB-1: jobs_core, cron and manual triggers"]
fn s03_a_sql_job_with_a_cron_schedule_is_created_through_the_sdk() -> Step {
    pending(
        "JB-1",
        "create a SQL job with run-as the service identity and a cron schedule; GET returns it",
    )
}

#[test]
#[ignore = "JB-1: scheduler, job computes, history and logs"]
fn s04_a_manual_run_succeeds_and_its_history_and_logs_are_readable() -> Step {
    pending(
        "JB-1",
        "trigger a run; it reaches SUCCESS; history lists it; the log holds the statement's output",
    )
}

#[test]
#[ignore = "JB-1: retries and repair"]
fn s05_a_failing_task_retries_then_a_repair_run_fixes_it() -> Step {
    pending(
        "JB-1",
        "a bad statement retries N times and fails; a repair run after the fix reruns only the failed task",
    )
}

#[test]
#[ignore = "JB-1: auto-pause after N failures (CG-2)"]
fn s06_a_job_that_keeps_failing_pauses_itself() -> Step {
    pending(
        "JB-1",
        "after N consecutive failures the job is paused and the run list says why",
    )
}

#[test]
#[ignore = "JB-1: run-as and the audit trail (with ID-1)"]
fn s07_every_run_is_audited_as_the_service_identity() -> Step {
    pending(
        "JB-1",
        "the audit log names the service identity as actor and the person who created the job",
    )
}

#[test]
#[ignore = "SD-1: webhooks"]
fn s08_a_webhook_receives_the_run_event_signed() -> Step {
    pending(
        "SD-1",
        "a receiver on 127.0.0.1 gets run.finished with a valid signature; a wrong secret fails verification",
    )
}

#[test]
#[ignore = "SD-1: the Terraform provider's first resources (repo terraform-provider-krishiv)"]
fn s09_terraform_creates_the_job_and_a_second_plan_is_empty() -> Step {
    pending(
        "SD-1",
        "apply creates the job resource; plan afterwards shows no change; destroy deletes it",
    )
}

#[test]
#[ignore = "SD-1: one deprecation end to end (AO1-8)"]
fn s10_a_deprecated_route_answers_with_its_deprecation_and_sunset_headers() -> Step {
    pending(
        "SD-1",
        "the deprecated route still works and carries Deprecation and Sunset; the SDK warns once",
    )
}
