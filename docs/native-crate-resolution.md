# Native crates.io resolution on Linux

From a standalone Rust package, set `ZED_CARGO_RESOLVER=native` and run `zed add rust:itoa@1.0.18`. This explicitly chooses the public crates.io sparse index, independent of Cargo configuration. Unset the variable to use the regular Cargo resolver.

The native profile accepts lowercase crate names, exact stable releases, and direct dependencies with no active downstream requirements or nonempty default features. Start with no dependencies or an exact matching v3/v4 lock in the supported layout. The embedded resolver refuses stale pins, yanked new versions, unsupported graphs and offline index requests. It never retries through Cargo. It preserves the project's manifest text around the edit and rewrites the lock in canonical package order.

The index supplies SHA-256 pins over HTTPS. Acquisition and verification of archive bytes happen separately during installation or build. Cargo still compiles trusted project code. Workspaces, patches, target-specific dependencies and feature selection are outside this profile.
