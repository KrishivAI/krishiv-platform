- Added: webhooks are sent. `platformd serve` sends a workspace's events to its webhooks, signed, from one copy of the
  process at a time, and a webhook's signing secret is stored encrypted under the install's root key. A slow receiver
  holds the other webhooks back for about 10 seconds at most.
- Upgrade: a migration adds columns to the empty table `webhook_endpoints`. An install without a root key makes no
  webhooks; see "The root key" in the install reference.
