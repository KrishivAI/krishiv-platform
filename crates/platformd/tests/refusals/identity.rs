// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's own account: password, passkeys, sessions, tokens and consents.

use krishiv_platform_types::{CredentialId, NoticeId, PlatformId as _, SessionId, TokenId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("add_passkey_begin", [200, 200, 200, 200]),
    ("add_passkey_finish", [400, 400, 400, 400]),
    // This install has no secrets store, so no authenticator app is offered.
    ("add_totp_begin", [503, 503, 503, 503]),
    ("add_totp_finish", [400, 400, 400, 400]),
    ("approve_device_request", [404, 404, 404, 404]),
    ("change_my_password", [400, 400, 400, 400]),
    ("create_my_token", [201, 201, 201, 201]),
    ("decide_client_consent", [400, 400, 400, 400]),
    ("delete_my_credential", [404, 404, 404, 404]),
    ("delete_my_current_token", [400, 400, 400, 400]),
    ("delete_my_session", [404, 404, 404, 204]),
    ("delete_my_token", [404, 404, 404, 204]),
    ("deny_device_request", [404, 404, 404, 404]),
    ("dismiss_my_notice", [404, 404, 404, 204]),
    ("get_client_consent", [400, 400, 400, 400]),
    ("get_device_request", [404, 404, 404, 404]),
    ("get_limits", [200, 200, 200, 200]),
    ("get_me", [200, 200, 200, 200]),
    ("list_my_credentials", [200, 200, 200, 200]),
    ("list_my_notices", [200, 200, 200, 200]),
    ("list_my_sessions", [200, 200, 200, 200]),
    ("list_my_tokens", [200, 200, 200, 200]),
    ("regenerate_my_recovery_codes", [409, 409, 409, 409]),
    ("rename_my_credential", [404, 404, 404, 404]),
    ("revoke_my_sessions", [204, 204, 204, 204]),
    ("update_me", [412, 412, 412, 412]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, token: Uuid) -> TestResult {
    w.session(w.admin).await?;
    let notice = w
        .plant(
            "INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
             SELECT $1, gen_random_uuid(), $3, 'credential.enrolled', 'credential', 'x' \
             WHERE $2::uuid IS NOT NULL RETURNING id",
        )
        .await?;
    w.name("notice", NoticeId::from_uuid(notice));
    let session = w
            .plant(
                "SELECT id FROM sessions WHERE org_id = $1 AND principal_id = $3 AND $2::uuid IS NOT NULL \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .await?;
    w.name("session", SessionId::from_uuid(session));
    w.name("token", TokenId::from_uuid(token));
    w.name("user_code", "BCDF-GHJK");
    // No one's credential: the routes are the caller's own.
    w.name("credential", CredentialId::from_uuid(Uuid::new_v4()));
    Ok(())
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        // Not the password: a change that worked would end the admin's other sessions.
        "change_my_password" => json!({
            "current": "not the password at all", "new": "another long enough password",
        }),
        "rename_my_credential" => json!({"name": "walked"}),
        "create_my_token" => json!({"name": "second"}),
        "update_me" => json!({"name": "renamed"}),
        _ => return None,
    })
}
