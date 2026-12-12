- Fixed: descriptions in `openapi.json` and the internal document no longer point at internal spec files, ADRs or
  spec sections (a token's scope, a workspace's state, sign-in fields, OIDC provider fields, `Idempotency-Key`, the
  statement route), nor name roadmap phases; a test keeps both API documents free of such pointers (`.md` names,
  `ADR`, also across a line break; a section of an RFC stays allowed).
