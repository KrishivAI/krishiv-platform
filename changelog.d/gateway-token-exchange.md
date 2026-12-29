- Internal: a compute can exchange a session's grant for a token of the AI gateway, for one query
  (`POST /internal/compute/v1/identity/gateway-token` on the compute-internal listener). The token has an audience of its
  own, lives at most 15 minutes and names the session's principal and who acts for it. Every exchange decides `RUN`
  again and writes one `token.gateway` audit record with the query's id. No engine asks yet.
