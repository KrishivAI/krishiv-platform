- Changed: the Iceberg REST catalog serves a workspace to that workspace's `admin` role (until grants exist);
  every other caller still sees no warehouse. A bearer token's scope and workspace limit apply on every Iceberg
  route: a `read` or `run` token is refused a write, and a token limited to other workspaces sees none here.
