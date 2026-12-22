- Added: trust rules for a service principal, at `/api/v1/org/service-principals/{service_principal}/trust-rules`. `GET` lists
  them with their maker, time and last use; `POST` (a console session only) makes one for GitHub, GitLab or Kubernetes
  workloads, at most 20 per service principal, and warns when a rule names an environment; `DELETE` removes one and
  every token it issued. An org admin alone makes a rule for another issuer, a Kubernetes rule or a rule that never
  ends. Both changes are recorded as `trust_rule.create` and `trust_rule.delete`.
