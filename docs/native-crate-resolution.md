# Native crates.io resolution on Linux

From a standalone Rust package, set `ZED_CARGO_RESOLVER=native` and run `zed add rust:itoa@1.0.18`. This explicitly chooses the public crates.io sparse index, independent of Cargo configuration. Unset the variable to use the regular Cargo resolver.

The native profile accepts lowercase crate names, exact stable releases, and exact direct pins. For each new transitive dependency Zed chooses the highest compatible stable, non-yanked version on first encounter. It rechecks existing checksums against the index and keeps locked versions. The graph is limited to 128 crates and 32 levels. A later incompatible requirement stops the edit. Use Cargo for backtracking, multiple versions, renamed dependencies, weak forwarding, implicit optional features or workspace features.

The resolver unions feature requests for a shared version, including default features, local aliases, explicit `dep:name` activation and strong `child/feature` forwarding. Dependency edges can disable defaults. For example, `zed add rust:quote@1.0.40` forwards the proc-macro feature to proc-macro2. Cargo still handles compilation and target-specific feature isolation. Start with no dependencies or an exact matching v3/v4 lock in the supported layout. The embedded resolver refuses stale pins, yanked new versions, unsupported graphs and offline index requests. It never retries through Cargo. It preserves the project's manifest text around the edit and rewrites the lock in canonical package order.

The index supplies SHA-256 pins over HTTPS. Acquisition and verification of archive bytes happen separately during installation or build. Cargo still compiles trusted project code. Workspaces, patches, target-specific dependencies and feature selection are outside this profile.
