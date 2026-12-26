---
description: "Building a platformd binary with extensions of its own: platformd::run(Extensions), the Tenancy seam and the suite every edition must pass."
---

# Extending the platformd binary

For people who build their own `platformd` binary from the platform's crates. It changes nothing for someone who
runs the released server.

## The entry point

`platformd`'s `main` is a shim over `platformd::run(Extensions)`. A binary of your own calls the same function with
its own value, and gets the same command words (`init`, `serve` and the rest).

```rust
#[tokio::main]
async fn main() -> std::process::ExitCode {
    platformd::run(platformd::Extensions::open()).await
}
```

`Extensions::open()` is what the released binary links.

## The workspace lifecycle seam

`Extensions::tenancy` is a `platformd::ext::Tenancy`: the workspace lifecycle routes and the background work behind
them. It has three methods:

| Method | What it returns |
|---|---|
| `entries()` | The public route entries it serves. They appear in the route table and in the OpenAPI document. |
| `mount(router, store)` | The router with the handlers of those entries. |
| `work(store)` | Its housekeeping work. |

`Extensions::open()` serves the workspace lifecycle routes (list, create, rename, delete, restore, retry).
`platformd::ext::OneWorkspace` is a `Tenancy` with no routes and no work: an install then has the one workspace that
`platformd init` makes.

## The suite

With the `ext-suite` feature of the `platformd` crate, `platformd::ext::tenancy_suite` checks an `Extensions` value
against a real, migrated database that has no organization yet:

1. every entry of `entries()` is on the public listener, and the route table assembles;
2. a member of one workspace gets `404` on every workspace route of another;
3. after the mount and one pass of the work, the workspace `platformd init` made is active and serves its home page;
4. the work items have unique names.

Run it in your own tests. It is a test tool: do not build a released binary with the feature.

This seam does not move or copy a workspace: there is no export or import of a workspace.
