- Added: the statement routes decide `RUN` on the compute with the access decision (grants, teams, roles,
  ownership) instead of refusing every statement. A member who holds nothing on the compute gets `404`; an
  organization admin without a workspace role sees the compute and is refused `403` with the chain naming the
  missing `RUN` (J6-C).
