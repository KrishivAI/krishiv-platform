- Fixed: the console's pages of a workspace (computes, SQL, queries, access, settings) read and change that
  workspace. They asked the server by the workspace's name, which it answers with 404.
- Fixed: "Load sample data" is on the "Set up with your agent" page also when the server does not offer the guided
  setup, and follows the install to its end.
- Fixed: a statement the engine refuses (a syntax error, an unknown table) shows the engine's message in the
  console. It said that the message is no longer available.
