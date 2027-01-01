// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dropping and reading replication slots on real servers. Ignored by default: `KRISHIV_TEST_LOGICAL_PG_URLS` lists
//! servers on this machine with `wal_level = logical`, one per major version, as
//! `postgres://user:password@host:port/database`, split by commas. The user is a superuser. The tests change settings of
//! the server, so they run one at a time (`-j 1`).

use std::error::Error;
use std::time::Duration;

use krishiv_platform_external_postgres::slot::{Doomed, Dropped, Fate, Field, drop_objects};
use krishiv_platform_external_postgres::slot_read::read_slot;
use krishiv_platform_external_postgres::{
    Client, Egress, Login, Reason, Transport, Zeroizing, connect,
};

type TestResult = Result<(), Box<dyn Error>>;

const LIMIT: Duration = Duration::from_secs(20);

/// One server of the list.
#[derive(Clone)]
struct Server {
    user: String,
    password: String,
    host: String,
    port: u16,
    database: String,
}

impl Server {
    fn all() -> Result<Vec<Self>, Box<dyn Error>> {
        let urls = std::env::var("KRISHIV_TEST_LOGICAL_PG_URLS")?;
        let servers: Option<Vec<Self>> = urls.split(',').map(Self::of).collect();
        servers.ok_or_else(|| "a URL has another form".into())
    }

    fn of(url: &str) -> Option<Self> {
        let (_, rest) = url.split_once("://")?;
        let (who, at) = rest.rsplit_once('@')?;
        let (user, password) = who.split_once(':')?;
        let (address, database) = at.split_once('/')?;
        let (host, port) = address.rsplit_once(':')?;
        Some(Self {
            user: user.to_owned(),
            password: password.to_owned(),
            host: host.to_owned(),
            port: port.parse().ok()?,
            database: database.to_owned(),
        })
    }

    async fn session(&self) -> Result<Client, Box<dyn Error>> {
        let egress = Egress {
            deny: Vec::new(),
            allow_loopback: true,
        };
        let socket = egress.reach(&self.host, self.port, LIMIT).await?;
        let login = Login {
            user: self.user.clone(),
            password: Zeroizing::new(self.password.clone()),
            database: self.database.clone(),
            application_name: "krishiv:test".to_owned(),
        };
        let (client, driver) = connect(socket, Transport::Loopback, &login, 1 << 20, LIMIT).await?;
        tokio::spawn(driver);
        Ok(client)
    }
}

/// A name that no other test of this run has.
fn name(server: &Server, what: &str) -> String {
    format!("krishiv_t_{what}_{}_{}", std::process::id(), server.port)
}

async fn make(client: &Client, name: &str) -> TestResult {
    client
        .batch_execute(&format!("CREATE PUBLICATION \"{name}\""))
        .await?;
    client
        .execute(
            "SELECT pg_create_logical_replication_slot($1, 'pgoutput')",
            &[&name],
        )
        .await?;
    Ok(())
}

async fn identity(client: &Client) -> Result<String, Box<dyn Error>> {
    let row = client
        .query_one(
            "SELECT system_identifier::text FROM pg_control_system()",
            &[],
        )
        .await?;
    Ok(row.try_get(0)?)
}

/// Whether the slot and the publication are there.
async fn there(client: &Client, name: &str) -> Result<(bool, bool), Box<dyn Error>> {
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_replication_slots WHERE slot_name = $1), \
             EXISTS (SELECT 1 FROM pg_publication WHERE pubname = $1)",
            &[&name],
        )
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

fn doomed(name: &str, id: &str, database: &str, publication: bool) -> Result<Doomed, String> {
    Doomed::new(name, id, database, publication).ok_or_else(|| format!("{name} is refused"))
}

async fn remove(client: &Client, name: &str) -> TestResult {
    client
        .execute(
            "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = $1",
            &[&name],
        )
        .await?;
    client
        .batch_execute(&format!("DROP PUBLICATION IF EXISTS \"{name}\""))
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs servers with wal_level = logical, named by KRISHIV_TEST_LOGICAL_PG_URLS"]
async fn a_drop_takes_both_and_can_be_run_again_from_every_step() -> TestResult {
    for server in Server::all()? {
        let client = server.session().await?;
        let (name, id) = (name(&server, "both"), identity(&client).await?);
        let target = doomed(&name, &id, &server.database, true)?;
        make(&client, &name).await?;
        let done = drop_objects(&client, &target, LIMIT).await?;
        assert_eq!(
            (done.slot, done.publication),
            (Fate::Dropped, Fate::Dropped)
        );
        assert!(done.confirmed_lsn.is_some());
        assert_eq!(there(&client, &name).await?, (false, false));

        // Cut off after everything was done, and nobody heard.
        let again = drop_objects(&client, &target, LIMIT).await?;
        assert_eq!(
            (again.slot, again.publication),
            (Fate::Absent, Fate::Absent)
        );
        assert!(again.is_finished());

        // Cut off between the slot and the publication.
        make(&client, &name).await?;
        client
            .execute("SELECT pg_drop_replication_slot($1)", &[&name])
            .await?;
        let rest = drop_objects(&client, &target, LIMIT).await?;
        assert_eq!((rest.slot, rest.publication), (Fate::Absent, Fate::Dropped));

        // A provided publication stays.
        make(&client, &name).await?;
        let theirs = doomed(&name, &id, &server.database, false)?;
        let kept = drop_objects(&client, &theirs, LIMIT).await?;
        assert_eq!(
            (kept.slot, kept.publication),
            (Fate::Dropped, Fate::Untouched)
        );
        assert!(kept.is_finished());
        assert_eq!(there(&client, &name).await?, (false, true));
        remove(&client, &name).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs servers with wal_level = logical, named by KRISHIV_TEST_LOGICAL_PG_URLS"]
async fn what_differs_from_the_record_is_left_alone() -> TestResult {
    for server in Server::all()? {
        let client = server.session().await?;
        let (name, id) = (name(&server, "other"), identity(&client).await?);
        make(&client, &name).await?;
        let stays = |done: &Dropped, field| {
            assert_eq!(done.slot, Fate::Differs(field), "port {}", server.port);
            assert_eq!(done.publication, Fate::Untouched);
            assert!(!done.is_finished());
        };
        let clone = doomed(&name, "73", &server.database, true)?;
        stays(
            &drop_objects(&client, &clone, LIMIT).await?,
            Field::SystemIdentifier,
        );
        let elsewhere = doomed(&name, &id, "another", true)?;
        stays(
            &drop_objects(&client, &elsewhere, LIMIT).await?,
            Field::Database,
        );
        // On another server an absent slot must not read as done.
        let absent = doomed(&format!("{name}_x"), "73", &server.database, true)?;
        stays(
            &drop_objects(&client, &absent, LIMIT).await?,
            Field::SystemIdentifier,
        );
        assert_eq!(there(&client, &name).await?, (true, true));
        remove(&client, &name).await?;

        // A slot of the same name that another program made.
        client
            .execute(
                "SELECT pg_create_logical_replication_slot($1, 'test_decoding')",
                &[&name],
            )
            .await?;
        let target = doomed(&name, &id, &server.database, true)?;
        stays(&drop_objects(&client, &target, LIMIT).await?, Field::Plugin);
        remove(&client, &name).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs servers with wal_level = logical, named by KRISHIV_TEST_LOGICAL_PG_URLS"]
async fn a_role_that_may_not_see_the_server_or_owns_nothing_drops_nothing() -> TestResult {
    for server in Server::all()? {
        let admin = server.session().await?;
        let (name, id) = (name(&server, "role"), identity(&admin).await?);
        make(&admin, &name).await?;
        admin
            .batch_execute(&format!(
                "CREATE ROLE \"{name}\" LOGIN REPLICATION PASSWORD 'not-a-secret'; \
                 REVOKE EXECUTE ON FUNCTION pg_control_system() FROM PUBLIC"
            ))
            .await?;
        let other = Server {
            user: name.clone(),
            password: "not-a-secret".to_owned(),
            ..server.clone()
        };
        let client = other.session().await?;
        let target = doomed(&name, &id, &server.database, true)?;
        let blind = drop_objects(&client, &target, LIMIT).await;
        admin
            .batch_execute("GRANT EXECUTE ON FUNCTION pg_control_system() TO PUBLIC")
            .await?;
        assert_eq!(blind?.slot, Fate::Differs(Field::SystemIdentifier));
        assert_eq!(there(&admin, &name).await?, (true, true));

        // It may drop the slot, and the publication is another role's.
        let half = drop_objects(&client, &target, LIMIT).await?;
        assert_eq!(half.slot, Fate::Dropped);
        assert_eq!(half.publication, Fate::Differs(Field::Owner));
        assert!(!half.is_finished());
        assert_eq!(there(&admin, &name).await?, (false, true));
        remove(&admin, &name).await?;
        admin
            .batch_execute(&format!("DROP ROLE \"{name}\""))
            .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs servers with wal_level = logical, named by KRISHIV_TEST_LOGICAL_PG_URLS"]
async fn a_slot_in_use_stays_and_its_reader_goes_on() -> TestResult {
    for server in Server::all()? {
        let (client, writer, maker) = (
            server.session().await?,
            server.session().await?,
            server.session().await?,
        );
        let (name, id) = (name(&server, "used"), identity(&client).await?);
        // A slot is held by its maker until every transaction that writes is over.
        writer
            .batch_execute("BEGIN; SELECT pg_current_xact_id()")
            .await?;
        let making = tokio::spawn({
            let name = name.clone();
            async move {
                maker
                    .execute(
                        "SELECT pg_create_logical_replication_slot($1, 'pgoutput')",
                        &[&name],
                    )
                    .await
            }
        });
        let active = async {
            loop {
                if let Some(slot) = read_slot(&client, &name, LIMIT).await?
                    && slot.active
                {
                    return Ok::<_, Reason>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(LIMIT, active).await??;
        let target = doomed(&name, &id, &server.database, true)?;
        let held = drop_objects(&client, &target, LIMIT).await?;
        assert_eq!(
            (held.slot, held.publication),
            (Fate::InUse, Fate::Untouched)
        );
        assert!(!held.is_finished());
        writer.batch_execute("COMMIT").await?;
        making.await??;
        assert_eq!(
            drop_objects(&client, &target, LIMIT).await?.slot,
            Fate::Dropped
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs servers with wal_level = logical, named by KRISHIV_TEST_LOGICAL_PG_URLS"]
async fn a_reading_tells_the_room_of_a_slot_and_when_it_is_lost() -> TestResult {
    for server in Server::all()? {
        let client = server.session().await?;
        let name = name(&server, "room");
        assert_eq!(read_slot(&client, &name, LIMIT).await?, None);
        make(&client, &name).await?;
        let fresh = read_slot(&client, &name, LIMIT).await?.ok_or("no slot")?;
        assert!(!fresh.active && !fresh.invalidated);
        assert_eq!(fresh.wal_status.as_deref(), Some("reserved"));
        assert!(fresh.written > 0 && fresh.confirmed_lsn.is_some());
        assert_eq!((fresh.bound, fresh.safe_wal_size), (None, None));

        client
            .batch_execute("ALTER SYSTEM SET max_slot_wal_keep_size = '1MB'")
            .await?;
        client.batch_execute("SELECT pg_reload_conf()").await?;
        // Each switch fills a segment of 16 MB; the checkpoint after them removes what the bound no longer keeps.
        let lost = async {
            loop {
                client
                    .batch_execute("SELECT pg_logical_emit_message(false, 'krishiv', 'x')")
                    .await?;
                client.batch_execute("SELECT pg_switch_wal()").await?;
                client.batch_execute("CHECKPOINT").await?;
                let slot = read_slot(&client, &name, LIMIT).await?.ok_or("no slot")?;
                if slot.wal_status.as_deref() == Some("lost") {
                    return Ok::<_, Box<dyn Error>>(slot);
                }
            }
        };
        let lost = tokio::time::timeout(LIMIT, lost).await;
        client
            .batch_execute("ALTER SYSTEM RESET max_slot_wal_keep_size")
            .await?;
        client.batch_execute("SELECT pg_reload_conf()").await?;
        assert_eq!(lost??.bound, Some(1 << 20), "port {}", server.port);
        let id = identity(&client).await?;
        // A lost slot is dropped like any other.
        let target = doomed(&name, &id, &server.database, true)?;
        assert!(drop_objects(&client, &target, LIMIT).await?.is_finished());

        let refused = read_slot(&client, "a'b", LIMIT).await;
        assert_eq!(refused, Err(Reason::ServerError("42602".to_owned())));
    }
    Ok(())
}
