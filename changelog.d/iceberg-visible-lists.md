- Fixed: listing namespaces or tables over Iceberg REST finds what you can see behind any number of items you cannot see.
  Before, a list could end empty when more than 1,000 hidden items came first.
- Upgrade: two migrations build indexes on the owner of `objects` and `schemas` without blocking writes; on a catalog with
  many tables they take a while.
