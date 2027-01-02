# Shared npm tarball cache on Unix

By default each [npm project](npm.md) uses `.zed/npm`. To reuse locked npm tarballs across projects, create a private directory once in a trusted location and opt in for each invocation.

```sh
mkdir -m 700 "$HOME/zed-native-cache"
export ZED_NATIVE_CACHE="$HOME/zed-native-cache"
zed install --npm --frozen
# From a second project with all tarballs already cached
ZED_NPM_OFFLINE=1 zed install --npm --frozen
```

The base must already exist at an absolute path with no symlink components or parent traversal. Both the base and its npm child must belong to the effective user and have mode 0700. Online installs can create the npm child. Offline cache misses leave it absent. Invalid configuration never falls back to the project cache.

Each tarball is keyed by the lock's SHA-512 digest and verified on read. A damaged entry fails even online. Remove that entry after investigating it to permit a fresh download. Projects must trust their own locks. Use different cache directories for different trust domains. This does not share node_modules, registry credentials or registry metadata.

Run `python3 scripts/check-npm-shared-cache.py target/debug/zed` with Node and network access for the initial pinned public package fetch.
