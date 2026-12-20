- Internal: four identity tests close their first test database before they open a second, so they no longer
  wait for good behind a test that alters the database roles.
