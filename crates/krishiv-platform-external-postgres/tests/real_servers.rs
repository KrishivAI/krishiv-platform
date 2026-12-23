// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The client against a real Postgres over TLS, and through PgBouncer when one is named. Ignored by default, because
//! it needs servers with a certificate for `db.test` from `KRISHIV_TEST_EXTERNAL_PG_CA` and a role `reader` that
//! signs in with SCRAM; `KRISHIV_TEST_EXTERNAL_PG_PORTS` lists their ports on 127.0.0.1.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_external_postgres::{
    ConnectError, Login, Roots, ServerTls, Transport, Verify, Zeroizing, connect,
};
use tokio::net::TcpStream;

type TestResult = Result<(), Box<dyn Error>>;

#[tokio::test]
#[ignore = "needs real servers, named by KRISHIV_TEST_EXTERNAL_PG_PORTS and _CA and _PASSWORD"]
async fn signs_in_over_tls_and_is_refused_with_a_wrong_password() -> TestResult {
    let ca = std::fs::read(std::env::var("KRISHIV_TEST_EXTERNAL_PG_CA")?)?;
    let password = std::env::var("KRISHIV_TEST_EXTERNAL_PG_PASSWORD")?;
    let tls = ServerTls::new("db.test", Roots::Pem(&ca), Verify::Full)?;
    for port in std::env::var("KRISHIV_TEST_EXTERNAL_PG_PORTS")?.split(',') {
        let port: u16 = port.parse()?;
        let mut login = Login {
            user: "reader".to_owned(),
            password: Zeroizing::new(password.clone()),
            database: "postgres".to_owned(),
            application_name: "krishiv:test".to_owned(),
        };
        let attempt = async |login: &Login| -> Result<_, Box<dyn Error>> {
            let socket = TcpStream::connect(("127.0.0.1", port)).await?;
            let transport = Transport::Tls(tls.clone());
            Ok(connect(socket, transport, login, 1 << 20, Duration::from_secs(20)).await)
        };
        let (client, driver) = attempt(&login).await??;
        let driver = tokio::spawn(driver);
        // Longer than one read, and an extended-protocol query, which PgBouncer has to carry.
        let row = client
            .query_one("SELECT current_user::text, repeat('x', $1)", &[&200_000])
            .await?;
        assert_eq!(row.get::<_, &str>(0), "reader", "port {port}");
        assert_eq!(row.get::<_, &str>(1).len(), 200_000, "port {port}");
        drop(client);
        driver.await??;
        login.password.push('x');
        let refused = attempt(&login).await?.err();
        assert!(
            matches!(&refused, Some(ConnectError::Server(state)) if state.sqlstate().starts_with("28") || state.sqlstate() == "08P01"),
            "port {port}: {refused:?}"
        );
    }
    Ok(())
}
