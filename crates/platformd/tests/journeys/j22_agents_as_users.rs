// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J22 Agents as users: an agent is a user of the platform with its own identity, limits and context tools, over MCP; no SQL data tools in 0.2. Checkpoint: Sat 01-16.
//!
//! Steps 1, 2, 3, 6, 7, 9 and 10 run over the public API and the MCP endpoint, with no engine: a statement is refused
//! before one is needed. Steps 4 and 5 need limits the platform stores but does not apply yet; step 8 needs an engine.

use std::error::Error;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderName, Method, StatusCode, header};
use krishiv_platform_catalog::iceberg::store::{Writer, create_managed_catalog};
use krishiv_platform_types::{PersonId, PlatformId as _};
use serde_json::{Value, json};
use uuid::Uuid;

use super::common::{Answer, CONSOLE_URL, Install, Step, pending};

const MCP: &str = "/w/default/mcp";
const HOST: &str = "console.krishiv.test";
const FORM: &str = "application/x-www-form-urlencoded";

/// An agent of the admin's, admitted to the workspace, with one credential.
struct Agent<'a> {
    install: &'a Install,
    id: String,
    credential: String,
    secret: String,
}

/// An agent's open MCP session.
struct Session<'a> {
    install: &'a Install,
    token: String,
    id: String,
}

async fn start(ports: RangeInclusive<u16>) -> Result<Install, Box<dyn Error>> {
    Install::start_without_engine(ports).await
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn text(body: &Value, field: &str) -> Result<String, Box<dyn Error>> {
    Ok(body[field]
        .as_str()
        .ok_or_else(|| format!("no {field}: {body}"))?
        .to_owned())
}

/// A JSON-RPC request to the MCP endpoint.
async fn mcp(
    install: &Install,
    token: Option<&str>,
    session: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Answer, Box<dyn Error>> {
    let bearer = token.map(|token| format!("Bearer {token}"));
    let mut with = vec![
        (header::HOST, HOST),
        (header::ACCEPT, "application/json, text/event-stream"),
    ];
    if let Some(bearer) = &bearer {
        with.push((header::AUTHORIZATION, bearer));
    }
    if let Some(session) = session {
        with.push((HeaderName::from_static("mcp-session-id"), session));
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let body = Body::from(body.to_string());
    install
        .exchange(Method::POST, MCP, "application/json", body, &with)
        .await
}

fn hello() -> Value {
    json!({
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "journey", "version": "0"},
    })
}

impl<'a> Agent<'a> {
    async fn named(install: &'a Install, name: &str) -> Result<Self, Box<dyn Error>> {
        let owner = PersonId::from_uuid(install.person).to_string();
        let agent = json!({
            "name": name, "purpose": "Answers questions.",
            "owner": {"kind": "person", "id": owner},
        });
        let made = install
            .console(Method::POST, "/api/v1/org/agents", Some(&agent), None)
            .await?
            .expect(StatusCode::CREATED)?;
        let id = text(&made, "id")?;
        let path = format!("/api/v1/w/{}/agents", install.ws);
        let admitted = install
            .console(Method::POST, &path, Some(&json!({"agent": id})), None)
            .await?;
        assert!(admitted.status.is_success(), "{}", admitted.body);
        let path = format!("/api/v1/org/agents/{id}/credentials");
        let made = install
            .console(Method::POST, &path, Some(&json!({})), None)
            .await?
            .expect(StatusCode::CREATED)?;
        Ok(Self {
            install,
            id,
            credential: text(&made, "client_id")?,
            secret: text(&made, "client_secret")?,
        })
    }

    /// The token route's answer to the agent's own credential, asked again while the signer is not there yet.
    async fn sign_in(&self) -> Result<Answer, Box<dyn Error>> {
        let form = [
            ("grant_type", "client_credentials"),
            ("client_id", &self.credential),
            ("client_secret", &self.secret),
            ("resource", &format!("{CONSOLE_URL}{MCP}")),
        ]
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .join("&");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let body = Body::from(form.clone());
            let answer = self
                .install
                .exchange(Method::POST, "/api/v1/auth/mcp-token", FORM, body, &[])
                .await?;
            if answer.status != StatusCode::SERVICE_UNAVAILABLE || Instant::now() >= deadline {
                return Ok(answer);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn session(&self) -> Result<Session<'a>, Box<dyn Error>> {
        let token = text(
            &self.sign_in().await?.expect(StatusCode::OK)?,
            "access_token",
        )?;
        let opened = mcp(self.install, Some(&token), None, "initialize", hello()).await?;
        assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
        let id = opened
            .headers
            .get("mcp-session-id")
            .ok_or("no session id")?
            .to_str()?
            .to_owned();
        Ok(Session {
            install: self.install,
            token,
            id,
        })
    }

    /// Lets the agent use the catalog, and read the table when `table` is given.
    async fn grant(&self, catalog: Uuid, table: Option<Uuid>) -> Step {
        let path = format!("/api/v1/w/{}/grants", self.install.ws);
        let mut grants = vec![(format!("catalog/{catalog}"), "USE")];
        grants.extend(table.map(|table| (format!("table/{table}"), "READ")));
        for (object, verb) in grants {
            let grant = json!({"object": object, "grantee": self.id, "verbs": [verb]});
            self.install
                .console(Method::POST, &path, Some(&grant), None)
                .await?
                .expect(StatusCode::OK)?;
        }
        Ok(())
    }
}

impl Session<'_> {
    async fn ask(&self, method: &str, params: Value) -> Result<Answer, Box<dyn Error>> {
        let (token, id) = (Some(self.token.as_str()), Some(self.id.as_str()));
        mcp(self.install, token, id, method, params).await
    }

    /// Whether the tool refused, and the object it answered.
    async fn tool(&self, name: &str, arguments: Value) -> Result<(bool, Value), Box<dyn Error>> {
        let call = json!({"name": name, "arguments": arguments});
        let body = self.ask("tools/call", call).await?.expect(StatusCode::OK)?;
        let result = &body["result"];
        let refused = result["isError"].as_bool().unwrap_or(false);
        if refused {
            let said = text(&result["content"][0], "text")?;
            return Ok((true, serde_json::from_str(&said)?));
        }
        // The text of an answer starts with a sentence for the model, so its object is read from here.
        Ok((false, result["structuredContent"].clone()))
    }
}

/// The catalog `main` with the table `main.s.orders`, which has a comment: the ids of both.
async fn orders(install: &Install) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, workspace, person) = (install.org, install.workspace, install.person);
    let writer = Writer {
        org_id: org,
        workspace_id: workspace,
        principal: person,
    };
    let (schema, table) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = install.db.store.workspace(org, workspace).await?;
    let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
    )
    .bind(org)
    .bind(workspace)
    .bind(schema)
    .bind(catalog.id)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by, comment) \
         VALUES ($1, $2, $3, $4, 'table', 'relation', 'orders', 'orders', $5, $5, 'One row per order.')",
    )
    .bind(org)
    .bind(workspace)
    .bind(table)
    .bind(schema)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
         VALUES ($1, $2, $3, 'iceberg', 's3://b/orders', true, $4)",
    )
    .bind(org)
    .bind(workspace)
    .bind(table)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((catalog.id, table))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s01_an_agent_gets_a_token_and_lists_tools() -> Step {
    let install = start(21_570..=21_574).await?;
    let refused = mcp(&install, None, None, "initialize", hello()).await?;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);

    let session = Agent::named(&install, "Support").await?.session().await?;
    let listed = session
        .ask("tools/list", json!({}))
        .await?
        .expect(StatusCode::OK)?;
    let tools: Vec<_> = listed["result"]["tools"]
        .as_array()
        .ok_or("no tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for tool in ["get_table_context", "search_terms", "query_history"] {
        assert!(tools.contains(&tool), "{tool} is listed: {tools:?}");
    }
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s02_the_agent_reads_context_through_the_tools() -> Step {
    let install = start(21_575..=21_579).await?;
    let (catalog, table) = orders(&install).await?;
    let agent = Agent::named(&install, "Support").await?;
    agent.grant(catalog, Some(table)).await?;
    let (refused, read) = agent
        .session()
        .await?
        .tool("get_table_context", json!({"table": "main.s.orders"}))
        .await?;
    assert!(!refused, "{read}");
    assert_eq!(read["description"], "One row per order.", "{read}");
    assert!(read["columns"].is_array(), "{read}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s03_a_tool_outside_the_role_is_refused() -> Step {
    let install = start(21_580..=21_584).await?;
    let (catalog, _) = orders(&install).await?;
    let agent = Agent::named(&install, "Support").await?;
    agent.grant(catalog, None).await?;
    let session = agent.session().await?;
    // A table it may not read answers as one that does not exist.
    let mut answers = Vec::new();
    for table in ["main.s.orders", "main.s.nothing"] {
        let (refused, said) = session
            .tool("get_table_context", json!({"table": table}))
            .await?;
        assert!(refused, "{table}: {said}");
        assert_eq!(said["code"], "not_found", "{table}: {said}");
        answers.push(said["message"].clone());
    }
    assert_eq!(answers[0], answers[1]);
    install.stop().await
}

/// The catalog tools name what the agent sees; a table it may not see is as absent as one that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s11_the_catalog_tools_show_what_the_agent_sees() -> Step {
    let install = start(21_615..=21_619).await?;
    let (catalog, table) = orders(&install).await?;
    let agent = Agent::named(&install, "Support").await?;
    agent.grant(catalog, None).await?;
    let session = agent.session().await?;
    let pattern = json!({"pattern": "ORD*"});

    let (refused, found) = session.tool("search_tables", pattern.clone()).await?;
    assert!(!refused, "{found}");
    assert_eq!(found["rows"], json!([]), "{found}");
    let (refused, said) = session
        .tool("describe_table", json!({"table": "main.s.orders"}))
        .await?;
    assert!(refused, "{said}");
    assert_eq!(said["code"], "not_found", "{said}");

    agent.grant(catalog, Some(table)).await?;
    let row = json!([["main.s", "orders", "false"]]);
    let (_, catalogs) = session.tool("list_catalogs", json!({})).await?;
    let names = catalogs["catalogs"].as_array().ok_or("no catalogs")?;
    assert!(names.contains(&json!("main")), "{catalogs}");
    let (refused, listed) = session
        .tool("list_tables", json!({"namespace": "main.s"}))
        .await?;
    assert!(!refused, "{listed}");
    assert_eq!(listed["rows"], row, "{listed}");
    assert_eq!(listed["status"], "complete", "{listed}");
    let (_, found) = session.tool("search_tables", pattern).await?;
    assert_eq!(found["rows"], row, "{found}");
    let (refused, described) = session
        .tool("describe_table", json!({"table": "main.s.orders"}))
        .await?;
    assert!(!refused, "{described}");
    assert_eq!(described["sample"], Value::Null, "{described}");

    // A schema that does not exist, a name of too many parts, an object of the caller's own space named as a
    // schema, and a `LIKE` wildcard that is only a character.
    for namespace in ["main.absent", "main.s.orders", "me.orders"] {
        let (refused, said) = session
            .tool("list_tables", json!({"namespace": namespace}))
            .await?;
        assert!(refused, "{said}");
        assert_eq!(said["code"], "not_found", "{said}");
    }
    let (_, found) = session
        .tool("search_tables", json!({"pattern": "ord%"}))
        .await?;
    assert_eq!(found["rows"], json!([]), "{found}");
    install.stop().await
}

#[test]
#[ignore = "AG-1: the limit is stored but not applied yet"]
fn s04_the_rate_limit_refuses_past_it() -> Step {
    pending(
        "AG-1",
        "the agent's rate limit refuses the call past it and names the limit",
    )
}

#[test]
#[ignore = "AG-1: the budget is stored but not applied yet"]
fn s05_the_budget_limit_stops_calls() -> Step {
    pending(
        "AG-1",
        "the agent's budget limit stops further calls and says so",
    )
}

/// A statement writes one audit record. Reads through the context tools write none; #314 gives every tool call a row
/// of `system.ai.agent_activity`, which is not the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s06_calls_are_audited_as_the_agent() -> Step {
    let install = start(21_585..=21_589).await?;
    let agent = Agent::named(&install, "Support").await?;
    let (refused, said) = agent
        .session()
        .await?
        .tool("run_query", json!({"sql": "SELECT 1"}))
        .await?;
    assert!(refused, "no engine runs here: {said}");

    let mut admin = install.db.connect_admin().await?;
    let principals: Vec<String> = sqlx::query_scalar(
        "SELECT principal_id FROM audit_records WHERE org_id = $1 AND action = 'mcp_statement.run'",
    )
    .bind(install.org)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(principals, [agent.id], "one record, of the agent");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s07_revoking_the_token_stops_the_agent() -> Step {
    let install = start(21_590..=21_594).await?;
    let agent = Agent::named(&install, "Support").await?;
    let session = agent.session().await?;
    session
        .ask("tools/list", json!({}))
        .await?
        .expect(StatusCode::OK)?;

    let path = format!(
        "/api/v1/org/agents/{}/credentials/{}",
        agent.id, agent.credential
    );
    install
        .console(Method::DELETE, &path, None, None)
        .await?
        .expect(StatusCode::NO_CONTENT)?;
    let after = session.ask("tools/list", json!({})).await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED, "{}", after.body);
    let again = agent.sign_in().await?;
    assert!(again.status.is_client_error(), "{}", again.body);
    install.stop().await
}

#[test]
#[ignore = "RT-1: needs a running engine in the journey stack"]
fn s08_a_statement_is_attributed_to_the_agent() -> Step {
    pending(
        "RT-1",
        "a statement the agent sends with its token to the statements API is attributed to it in the query history",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s09_the_console_lists_the_agents() -> Step {
    let install = Install::start().await?;
    let agent = Agent::named(&install, "Support").await?;
    let agents = format!("/api/v1/w/{}/agents", install.ws);
    let listed = install
        .console(Method::GET, &agents, None, None)
        .await?
        .expect(StatusCode::OK)?;
    let items = listed["items"].as_array().ok_or("no items")?;
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["id"], agent.id.as_str(), "{listed}");
    assert_eq!(items[0]["name"], "Support", "{listed}");

    let path = format!("{agents}/{}/limits", agent.id);
    let limits = json!({"limits": {"tool_calls_per_minute": 30}});
    install
        .console(Method::PUT, &path, Some(&limits), Some("\"0\""))
        .await?
        .expect(StatusCode::OK)?;
    let read = install
        .console(Method::GET, &path, None, None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(read["limits"]["tool_calls_per_minute"], 30, "{read}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_no_access_is_not_found() -> Step {
    let install = Install::start().await?;
    let agent = Agent::named(&install, "Support").await?;
    let (_, other) = install.operator("someone-else").await?;
    let path = format!("/api/v1/org/agents/{}", agent.id);
    install
        .console(Method::GET, &path, None, None)
        .await?
        .expect(StatusCode::OK)?;
    install
        .call(&other, Method::GET, &path, None, None)
        .await?
        .expect(StatusCode::NOT_FOUND)?;
    install.stop().await
}
