- Changed: in `openapi.json`, every state, kind and code (the error `code` among them) that an answer can carry
  is `anyOf` its known values and any string, still marked `"x-krishiv-open": true`, so a client that validates an
  answer accepts a value added later. In a request (a query parameter, a request body) such a field keeps its closed
  list with the mark, since the server refuses a value it does not know. A statement result's cell is any JSON
  value, not an object.
- Changed: the request type and the document's schema of `POST …/statement-tokens` are one of two forms, `{}` or
  both `statement` and `space` (neither `null`); the route's handler, when it comes, refuses a half pair with
  `400 invalid_request`.
- Fixed: the document marks the body of `POST /api/v1/auth/oidc/{provider}:begin` optional, as the server
  treats it, and a grant's `source` object forms refuse other fields.
