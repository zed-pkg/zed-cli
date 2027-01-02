# npm projects

Run `zed install` in a folder with a `package.json`, and then use the project's usual tools (`node`, `npx`, `npm run build`). Zed does not run npm for this and does not need it.

```sh
zed install            # writes package-lock.json when there is none, then node_modules
zed install --frozen   # refuses to write a lock
zed add npm:ms@2.1.3   # adds one exact version to package.json and the lock (Linux)
```

This works on macOS and Linux. In a folder that also has another manifest (`.zpkg.toml`, `Cargo.toml`, an Atto manifest), use `zed install --ecosystem npm`, which needs an existing lock.

## What it does

- **With a lock:** zed installs exactly what `package-lock.json` (or `npm-shrinkwrap.json`) says. It reads versions 2 and 3. When the lock does not match a `package.json`, zed stops and changes nothing.
- **Without a lock:** zed chooses versions and folders by npm's rules, including peers, and writes a lock that `npm ci` accepts. Packages that share a peer with the package that uses them stay next to it, where npm sometimes separates them.
- **node_modules:** zed builds the new folders first and swaps them in at the end. Like `npm ci`, it replaces what zed or npm installed before, with any caches inside. It refuses to touch a `node_modules` from pnpm, Yarn or an unknown source.
- **Workspaces:** folders from `workspaces`, with patterns such as `packages/*` and `!packages/old`, are linked into `node_modules`. So are `file:` dependencies on folders inside the project, when the lock has them. Commands of these folders are made executable.

## Checks

- Every archive comes from `registry.npmjs.org`, from the address of the package that the lock names, and must match the lock's SHA-512 integrity.
- Links and special files in an archive are left out. So are packages inside it that it does not declare as bundled.
- Zed never runs install scripts, neither those of packages nor the project's own. It lists the packages that have one. Run `npm rebuild <package>` for those that you trust and that do not work without it.

## Limits

- `yarn.lock`, `pnpm-lock.yaml` and Bun locks are not read.
- Packages from Git, other addresses or other registries are refused. When `.npmrc` or the environment names another registry for a package, zed does not look for it on the public one.
- Without a lock, zed cannot follow `overrides`, `before` or `min-release-age`, or dependencies on folders. Make the lock with `npm install --package-lock-only`, and `zed install` can use it.
- Zed does not check `engines`, and always installs development dependencies.

## Settings

- `ZED_NATIVE_CACHE` shares downloaded archives between projects, see [the cache guide](npm-shared-cache.md). By default they are in the project, in `.zed/npm`, which Git ignores.
- `ZED_NPM_OFFLINE=1` uses only the cache. It needs a lock.
- `NODE_EXTRA_CA_CERTS` adds certificates for networks that inspect traffic, as in Node.js.
- `legacy-peer-deps` in `.npmrc` is followed when zed writes a lock.
