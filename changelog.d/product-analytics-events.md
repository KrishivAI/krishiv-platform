- Added: product-analytics events, off until an organization has `analytics.events` on. A folder storage root keeps them
  in its staging folder; `POST /api/v1/me/product-events` takes the console's events. An organization admin turns it on with
  `PUT /api/v1/org/settings/analytics.events` and the value `on`. `analytics.retention_days` (7 to 395, default 90) is stored for the
  retention job, which is not in this release: staged event files are kept, and events already queued are still written after
  the setting is turned off.
