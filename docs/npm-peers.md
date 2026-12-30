# Explicit npm peers

When a package needs a peer, declare the provider in the application's dependencies or devDependencies. For example, a plugin declaring `"peerDependencies": {"host": "^2.0.0"}` can use a direct `host` dependency locked to 2.1.3. A peer used by a production package counts towards the runtime dependency closure even if declared under devDependencies.

Zed preserves peer declarations when generating v3 locks. Both generation and frozen install validate the nearest visible provider before downloading tarballs and compare peer declarations in the extracted package to the lock before publication.

Supported requirements are complete stable versions, caret and tilde ranges with complete stable lower bounds. Missing, incompatible, transitive-only or shadowed providers fail. A nested copy is rejected even if it has a compatible version. Zed does not automatically install peers or backtrack. Root peer declarations, peer metadata including optional peers, peer-only lock markers, self peers and overlapping dependency and peer declarations are unsupported.

Run `cargo test --locked --lib npm_ci` and `python3 scripts/check-npm-graph.py target/debug/zed-npm-ci` after building the binary. The latter uses local tarballs and runs a Node consumer.
