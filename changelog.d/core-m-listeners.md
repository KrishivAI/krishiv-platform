- Added: `platformd`'s four listeners: public, program-internal (`/internal/v1/`, a Unix socket on one machine whose
  peer's user is a configured program), compute-internal (`/internal/compute/v1/`, an internal token per caller) and
  ops (`/livez`, `/readyz`, `/metrics`). Every internal route names the caller kinds it admits and the object they
  may name; any other caller is refused before the handler runs.
- Added: `GET /api/v1/w/{ws}/operations/{op}` and `GET /api/v1/org/operations/{op}` wait up to 30 seconds with
  `wait_seconds` and end as soon as the operation does; `POST .../operations/{op}:cancel` cancels an operation where
  its kind allows it. Housekeeping removes idempotency keys after 24 hours and finished operations after 7 days.
