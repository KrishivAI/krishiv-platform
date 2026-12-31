- Added: an alert sends an email when it triggers and when that ends, and when it cannot be checked, through the
  organization's mail server. A new alert writes to the person who made it; `recipients` on a create or an update of an
  alert names up to 20 people of the workspace, and an alert's answer lists them. The email has the alert's name, what
  happened and a link, not the value. Alerts use at most four fifths of `[mail] daily_limit`.
- Added: the metric `krishiv_platform_dashboards_alert_mails_total` counts the emails by result.
- Upgrade: an alert that was made before names nobody, so it sends no email until its `recipients` are set.
