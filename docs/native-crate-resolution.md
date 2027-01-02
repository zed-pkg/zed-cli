# Native crates.io resolution on Linux

From a standalone Rust package, set `ZED_CARGO_RESOLVER=native` and run `zed add rust:itoa@1.0.18`. This explicitly chooses the public crates.io sparse index, independent of Cargo configuration. Unset the variable to use the regular Cargo resolver.

The native profile accepts lowercase crate names, exact stable releases, and exact direct pins. For each new transitive dependency Zed chooses the highest compatible stable, non-yanked version on first encounter. It rechecks existing checksums against the index and keeps locked versions. The graph is limited to 128 crates and 32 levels. If a later requirement conflicts, the resolver retries new choices in descending order for up to 64 attempts per direct dependency. It keeps earlier pins fixed. The index cache is limited to 128 names and 32 MiB per edit.

Different compatibility lines can coexist, including rand_core 0.5 and 0.6. Zed qualifies ambiguous package names with exact versions in Cargo.lock and merges features separately for each version. A requirement matching several selected versions is refused. Integrity and unsupported metadata errors stop resolution immediately. Use Cargo for general dependency solving, renamed dependencies, inactive weak forwarding, implicit optional features or workspace features.

The resolver unions feature requests for a shared version, including default features, local aliases, explicit `dep:name` activation and strong `child/feature` forwarding. Dependency edges can disable defaults. For example, `zed add rust:quote@1.0.40` forwards the proc-macro feature to proc-macro2. Cargo still handles compilation and target-specific feature isolation. Start with no dependencies or an exact matching v3/v4 lock in the supported layout. The embedded resolver refuses stale pins, yanked new versions, unsupported graphs and offline index requests. It never retries through Cargo. It preserves the project's manifest text around the edit and rewrites the lock in canonical package order.

The index supplies SHA-256 pins over HTTPS. Acquisition and verification of archive bytes happen separately during installation or build. Cargo still compiles trusted project code. Workspaces, patches and target-specific transitive sparse metadata remain outside this profile.

## Existing target and feature declarations

The native resolver can extend a pinned standalone project with exact direct dependencies such as the following.

```toml
[dependencies]
syn = { version = "=2.0.117", default-features = false, features = ["parsing", "full"] }

[target.'cfg(windows)'.dependencies]
quote = "=1.0.40"
syn = { version = "=2.0.117", default-features = false, features = ["printing", "proc-macro"] }
```

Run `ZED_CARGO_RESOLVER=native zed add rust:itoa@1.0.18` with a matching Cargo.lock. Zed keeps the Windows pins even on Linux. It combines feature requests for identical direct pins across target sections when checking the complete lock. Cargo evaluates target expressions and selects features when building. The native resolver supports weak forwarding such as `quote?/proc-macro` when another request independently activates that optional dependency.

Use Cargo for conflicting direct pins, optional root dependencies, target-specific build or development dependencies, custom registries and path or Git sources. The resolver leaves both input files untouched on rejection.

On Linux, `bash scripts/check-cargo-targets.sh target/debug/zed` verifies both dependency trees and runs the host binary offline. The Windows assertion checks the dependency tree only.
