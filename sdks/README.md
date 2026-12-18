# SDKs

Python (`python/`, package `krishiv-platform`, import `krishiv_platform`) and TypeScript (`typescript/`, package
`@krishiv/platform`) SDKs of the Platform API, under Apache-2.0. **In development; not yet released.**

Each has a generated part and a small client written by hand around it (sign-in token, errors, repeat keys,
paging).

| Generated file | From | Command |
|---|---|---|
| `python/src/krishiv_platform/_generated.py` | `openapi.json` | `cargo xtask sdks` (checked by the `generated` gate) |
| `typescript/src/schema.gen.ts` | `openapi.json` | `pnpm gen` in `typescript/` (openapi-typescript, as the console) |

Not yet here: a CI job that checks the TypeScript file and runs both clients' tests, waiting on long work in the
TypeScript client, device sign-in, and publishing.
