# Krishiv Console (`ui/`)

The platform's console: SvelteKit 3 as a single-page application, a pnpm workspace with one private
application, `apps/console`. Node.js and pnpm versions are pinned (`.node-version`, `packageManager`); every
dependency is exact and the lock file is installed frozen.

```text
cd ui && pnpm install --frozen-lockfile cd apps/console pnpm build # generated-message check, vite build, start-script hash
-> build/csp-script-hashes.json pnpm check && pnpm lint && pnpm test:unit pnpm check:built # built-file scan (no inline
style, handler, eval) and U5 budgets (budgets.json) pnpm test:e2e # Playwright against build/ under the production header
(scripts/serve.js) pnpm test:e2e:container # the same plus the screenshot gate, in the pinned Playwright image (CI's form)
./scripts/e2e-container.sh --update # rewrite tests/screens/ after a visual change ./scripts/check-reproducible.sh # two
builds give an identical tree pnpm gen:api # src/lib/api/schema.gen.ts from api/openapi.stub.json (the generated
openapi.json from API0-3) pnpm gen:messages # src/lib/i18n/gen/ from messages/en/*.json, with the en-XA pseudo-locale
```

Rules the checks hold (U5-U6):

- **Policy:** `script-src 'self'` plus the hash of the fallback page's start script, `style-src 'self'`, nothing
  inline. `scripts/serve.js` stands in for platformd's serving until platformd serves the built files.
  `patches/@sveltejs__kit@3.4.0.patch` removes the inline style of SvelteKit's route announcer; `src/app.css` hides
  it instead. A SvelteKit upgrade must carry the patch forward or the policy test fails.
- **Network:** only `client.ts`, `data-plane.ts` and `part.ts` in `src/lib/api/` call `fetch` (ESLint).
  `client.ts` sends `X-Krishiv-Csrf` and turns the error object into `ApiError`.
- **Text:** every visible string is a message in `messages/en/<area>.json` (keys camelCase, never built from
  pieces); the en-XA run fails on text that is not from the catalog. TA5.9 (c): Paraglide was not taken because
  its SDK fetches a plugin from a CDN at build time.
- **Imports:** `#lib/*` (Node subpath imports; SvelteKit 3 deprecates `$lib`), with the file's extension.
- **Pages:** a new route gets a U5 class in `budgets.json` and an entry in `tests/u6.spec.ts` and
  `tests/screens.spec.ts`.
- **Test secrets:** a token, key or secret in a test or stub always has a plainly fake form, such as
  `kpat_example_example_example` or `ksat_example_example_example`, never random-looking characters. The `secrets` job scans
  every commit of a PR, so a realistic value that a later commit removes still fails it; only the owner may add a
  `.gitleaksignore` line.
