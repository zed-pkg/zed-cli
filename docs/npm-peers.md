# npm peer providers

Run `ZED_NPM_AUTO_PEERS=1 zed add npm:redux-thunk@3.1.0` to add missing required peers as exact production dependencies alongside the requested package. Then run `zed install --ecosystem npm`. Zed selects the highest stable version satisfying all currently visible requirements for each missing provider. Existing root declarations take precedence. It allows up to eight rounds of new providers and 32 names per round. Later conflicts fail without backtracking or publishing the edit. The switch affects only npm add. Standalone lock generation and frozen installs continue to require explicit providers.

## Default behavior

When a package needs a peer, declare the provider in the application's dependencies or devDependencies. For example, a plugin declaring `"peerDependencies": {"host": "^2.0.0"}` can use a direct `host` dependency locked to 2.1.3. A peer used by a production package counts towards the runtime dependency closure even if declared under devDependencies.

Zed preserves peer declarations when generating v3 locks. Both generation and frozen install validate the nearest visible provider before downloading tarballs and compare peer declarations in the extracted package to the lock before publication.

Supported requirements are complete stable versions, caret and tilde ranges with complete stable lower bounds. Missing, incompatible, transitive-only or shadowed providers fail. A nested copy is rejected even if it has a compatible version. Automatic selection is off by default. Root peer declarations, peer metadata including optional peers, peer-only lock markers, self peers and overlapping dependency and peer declarations are unsupported.

Run `cargo test --locked --lib npm_ci` and `python3 scripts/check-npm-graph.py target/debug/zed-npm-ci` after building the binary. The latter uses local tarballs and runs a Node consumer.
