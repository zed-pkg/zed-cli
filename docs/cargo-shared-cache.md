# Shared crates.io archive cache

The Linux vendor command optionally shares verified archive bytes across trusted workspaces for one user. Set `ZED_NATIVE_CACHE` to an existing absolute, user-owned mode 0700 directory. Symlinks in that path are rejected. Linux procfs must be available. Zed creates the private `cargo` subdirectory and stores each archive as `<Cargo.lock SHA-256>.crate`.

Every hit is size-bounded and rehashed. A corrupted hit fails the install. After examining the corruption, remove the damaged cache entry explicitly before retrying. Misses read from `ZED_CRATE_DIR` when configured, otherwise from crates.io. The presence of `ZED_CRATE_OFFLINE` disables HTTP acquisition even on a miss. Leave it unset to allow downloads. The default with no shared cache still uses the original archive source directly.

Only archives whose checksum, extraction and package identity pass are published. Concurrent writers cannot overwrite a winner. A later failure may leave verified cache entries, while project output remains staged until completion. The cache does not store executable outputs, authorize build scripts, validate the trustworthiness of a lock file, or isolate processes running under the same user.

Run `python3 scripts/check-cargo-shared-cache.py target/debug/zed-cargo-vendor` after building the binary. The test fetches the pinned itoa package or reads it from the configured local archive directory, then exercises separate consumers and concurrent publication.
