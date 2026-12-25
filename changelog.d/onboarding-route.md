- Added: `GET /api/v1/w/{ws}/onboarding` answers the caller's setup steps in a workspace (installed, organization, agent
  connected, data connected, first query), each read from the install's own records, and where the workspace's sample
  stands. `:dismiss` and `:restore` hide and show the setup page for the caller. The console's page stays closed in this
  release.
