# npm workspace installs on Linux

Use a trusted private project with an explicit list such as `"workspaces": ["packages/app", "packages/lib"]`. Give each directory a package.json with a unique lowercase name and stable version. A dependency on another member uses its name and a matching version, caret or tilde range with a complete lower bound.

Run `zed-npm-ci --lock` at the root to create a v3 lock, then `zed install --ecosystem npm`. To replay from a warm cache set `ZED_NPM_OFFLINE=1`. Zed installs compatible shared registry packages once at the root and links workspace directories using relative paths. Local sources remain live and are not content-pinned. Use a quiescent tree without concurrent writers.

This initial profile supports production dependencies and up to 32 explicit members. Member directories must be real and free of nested node_modules. Incompatible root requirements fail. Globs, dev dependencies, workspace protocols, nested workspaces, member peers and workspace edits through zed add are outside this profile. External locks must match the supported root, member and link metadata. Run `bash scripts/check-npm-workspaces.sh` after building zed and zed-npm-ci to test both lockfile directions.
