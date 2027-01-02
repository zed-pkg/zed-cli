# Reuse Go downloads across projects

On Linux, create a cache directory owned by your account. Use an absolute path with no symlink components or parent traversal.

```sh
mkdir -m 700 "$HOME/.zed-native-cache"
export ZED_NATIVE_CACHE="$HOME/.zed-native-cache"
zed install --ecosystem go
```

In another project with the same pinned leaf dependency, use the same environment and add `--go-offline`. Each project must supply both trusted go.sum checksums independently. Go binaries and build caches stay separate. Only verified module archives and go.mod downloads are shared.

Zed creates a private go subdirectory on first online use. Online cache hits undergo the same identity and checksum checks as offline hits. A missing online entry triggers a download. Corruption stops installation. Remove invalid entries before retrying online. Keep the parent and go directories private. Unset ZED_NATIVE_CACHE to return to the project-local .zed-go-cache.

In a checkout of this repository, run `cargo build --locked --bin zed-go` and then `bash scripts/check-zed-go-shared.sh --build` for concurrent publication, cross-project installation, permissions, tamper and offline checks.
