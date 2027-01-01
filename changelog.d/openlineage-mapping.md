- Added: an admin can have a workspace's lineage sent to an OpenLineage receiver, such as Marquez or DataHub. It is
  off until an admin switches it on. Each finished run is sent with the tables, files and topics it read and wrote.
  The SQL text and the tables in people's own schemas are sent only if the admin chooses so.
