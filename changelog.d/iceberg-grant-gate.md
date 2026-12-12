- Security: the Iceberg REST catalog decides on the caller's grants, no longer on the workspace `admin` role alone: a
  caller sees a catalog, namespace or table, and may act on it, as the access decision gives it (`USE` on every object
  above, a verb on the object; ownership is `MANAGE`), read once per request. The organization admin role gives no
  data right there: an organization admin sees only what its own membership, roles, grants and ownership give. A
  member with no grant sees no catalog; a revoked grant hides the object on the next request; a table load's `ETag`
  covers the workspace's permission version, so a grant change ends every `304`. For the compute-internal listener, a
  layer takes the acting principal from `x-krishiv-act-as-user` only with a member's compute token and only when that
  principal owns an open statement on the member (else `403` `KRISHIV_CATALOG_PRINCIPAL_REQUIRED`), limited to the
  token's workspace; no compute-internal listener is served yet, so nothing reaches it.
