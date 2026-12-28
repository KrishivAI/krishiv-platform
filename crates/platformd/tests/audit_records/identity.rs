// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The caller's own account, credentials, sessions and tokens.

use serde_json::{Value, json};

use super::{Area, As, CONSOLE_URL, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "identity",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        let home = run.w.home();
        own(run, &home).await?;
        last(run).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 18] = [
    "add_passkey_begin",
    "add_passkey_finish",
    "add_totp_begin",
    "add_totp_finish",
    "approve_device_request",
    "change_my_password",
    "create_my_token",
    "decide_client_consent",
    "delete_my_credential",
    "delete_my_current_token",
    "delete_my_session",
    "delete_my_token",
    "deny_device_request",
    "dismiss_my_notice",
    "regenerate_my_recovery_codes",
    "rename_my_credential",
    "revoke_my_sessions",
    "update_me",
];

/// No allowed call here: they need an authenticator or a second step. The tests of their crate make them.
const WITHOUT_ALLOWED: [&str; 6] = [
    "add_passkey_finish",
    // Needs the secrets store, which this install has none of; the identity crate's tests make it.
    "add_totp_begin",
    "add_totp_finish",
    // Only a second credential may go, which needs an authenticator; the identity crate's tests delete one.
    "delete_my_credential",
    "regenerate_my_recovery_codes",
    // Names a passkey or a code app only, which need an authenticator; the identity crate's tests rename one.
    "rename_my_credential",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 9] = [
    // Fails only of an error of ours.
    "add_passkey_begin",
    // As above: without the secrets store it is refused before a change is attempted.
    "add_totp_begin",
    // A wrong code or challenge is refused before a change is attempted.
    "add_totp_finish",
    // `404` for a request that is not there, was decided or has ended; else only an error of ours.
    "approve_device_request",
    // `404` for a session or a token that is not the caller's; else only an error of ours.
    "delete_my_session",
    "delete_my_token",
    // As `approve_device_request`.
    "deny_device_request",
    // `404` for a notice that is not the caller's; else only an error of ours.
    "dismiss_my_notice",
    // Fails only of an error of ours.
    "revoke_my_sessions",
];

/// The caller's own: the settings, a token, a passkey, a device and a client.
async fn own(run: &mut Run<'_>, home: &str) -> TestResult {
    run.made("update_me", with("", json!({"theme": "dark"})))
        .await?;
    run.fails("update_me", stale("", json!({"theme": "light"})))
        .await?;
    let made = run
        .made(
            "create_my_token",
            with("", json!({"name": "ci", "scope": "read"})),
        )
        .await?;
    let late = json!({"name": "late", "scope": "read", "expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_my_token", with("", late)).await?;
    run.made("delete_my_token", to(&text(&made["token"], "id")?))
        .await?;
    run.who = As::Token(run.token);
    run.made("delete_my_current_token", to("")).await?;
    run.who = As::Session(run.session);
    // A session is no token.
    run.fails("delete_my_current_token", to("")).await?;
    // There is no second step the codes would replace.
    run.fails("regenerate_my_recovery_codes", to("")).await?;
    let begun = run.made("add_passkey_begin", to("")).await?;
    let credential = json!({"id": "AA", "rawId": "AA", "type": "public-key",
                            "response": {"clientDataJSON": "AA", "attestationObject": "AA"}});
    let finish =
        json!({"challenge_id": begun["challenge_id"], "credential": credential, "name": "Laptop"});
    run.fails("add_passkey_finish", with("", finish)).await?;
    for operation in ["approve_device_request", "deny_device_request"] {
        let (_, body) = run
            .w
            .send(
                "POST",
                "/api/v1/auth/device",
                None,
                "",
                &json!({"client_name": "krishiv"}),
            )
            .await?;
        run.w.new_records().await?;
        let code = text(&body, "user_code")?;
        run.made(operation, to(&code)).await?;
    }
    let (_, client) = run
        .w
        .send(
            "POST",
            "/api/v1/auth/clients",
            None,
            "",
            &json!({"client_name": "an editor", "redirect_uris": ["http://127.0.0.1/callback"]}),
        )
        .await?;
    run.w.new_records().await?;
    let asked = |id: &str| {
        json!({"allow": false, "request": {
            "response_type": "code", "client_id": id, "redirect_uri": "http://127.0.0.1/callback",
            "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            "code_challenge_method": "S256", "resource": format!("{CONSOLE_URL}/w/{home}/mcp"),
        }})
    };
    run.made(
        "decide_client_consent",
        with("", asked(&text(&client, "client_id")?)),
    )
    .await?;
    run.fails("decide_client_consent", with("", asked("not-registered")))
        .await?;
    Ok(())
}

/// The credentials, the password and the sessions. Last of all: a revoked session makes no other call.
async fn last(run: &mut Run<'_>) -> TestResult {
    let (_, credentials) = run
        .w
        .send(
            "GET",
            "/api/v1/me/credentials",
            Some(run.who),
            "",
            &Value::Null,
        )
        .await?;
    let password = credentials["items"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["kind"] == "password"))
        .ok_or_else(|| format!("no password: {credentials}"))?;
    let password = text(password, "id")?;
    // A password has no name.
    run.fails(
        "rename_my_credential",
        with(&password, json!({"name": "mine"})),
    )
    .await?;
    run.fails(
        "change_my_password",
        with(
            "",
            json!({"current": "not the password at all", "new": "another long enough password"}),
        ),
    )
    .await?;
    run.made(
        "change_my_password",
        with(
            "",
            json!({"current": "a long enough password", "new": "another long enough password"}),
        ),
    )
    .await?;
    run.made(
        "change_my_password",
        with(
            "",
            json!({"current": "another long enough password", "new": "a long enough password"}),
        ),
    )
    .await?;
    run.w.session().await?;
    let (_, listed) = run
        .w
        .send(
            "GET",
            "/api/v1/me/sessions",
            Some(run.who),
            "",
            &Value::Null,
        )
        .await?;
    let other = listed["items"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["current"] == false))
        .ok_or_else(|| format!("no other session: {listed}"))?;
    let notice = run.w.notice().await?;
    run.made("dismiss_my_notice", to(&notice)).await?;
    run.made("delete_my_session", to(&text(other, "id")?))
        .await?;
    // The password is the only way in the organization takes.
    run.fails("delete_my_credential", to(&password)).await?;
    run.made("revoke_my_sessions", to("")).await?;
    Ok(())
}
