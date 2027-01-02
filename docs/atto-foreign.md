# Packages of other package managers in Atto projects

An actor written in Python, JavaScript, Go, Java or Rust needs packages from its own ecosystem. List them in `.atto.foreign.toml`, next to the Atto manifest, and run `zed install`:

```toml
[dependencies]
"pypi/requests" = ">=2.32,<3"
"npm/express" = "4.21.2"
"crates-io/serde" = { version = "1.0.230", features = ["derive"] }
"go-proxy/github.com/spf13/cobra" = "v1.8.1"
"maven/com.google.guava:guava" = "33.0.0-jre"

[files.jq]
macos-aarch64 = { url = "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-macos-arm64", sha256 = "<64 hex digits>", executable = true }
linux-x86_64 = { url = "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-linux-amd64", sha256 = "<64 hex digits>", executable = true }
```

They are not Atto packages, so they cannot be in `[dependencies]` of an Atto manifest, and compilers never read this file.

`zed install` also installs what these packages need themselves. Everything goes into `.zed/foreign`. Commit `.atto.foreign.toml` and the `.atto.foreign.lock` that Zed writes, and leave `.zed` out of Git. `zed install --frozen` installs exactly what the lock names, and fails if it does not match the manifest.

## Use them

```sh
eval "$(zed attolang foreign)"
python3 actor.py
```

| Language | What finds the packages |
| --- | --- |
| Python | `PYTHONPATH` |
| JavaScript | `NODE_PATH`, for `require`. Node.js ignores it for `import`; link `.zed/foreign/npm/node_modules` next to the program for that |
| Java | `CLASSPATH`. Java ignores it with `-cp` or `-jar`; add `$CLASSPATH` to `-cp` then |
| Go | `GOMODCACHE`, and `GOPROXY=off` so that Go downloads nothing else. The program has its own `go.mod` |
| Rust | `cargo --config "$ATTO_FOREIGN/crates-io/config.toml" --offline build`. The program has its own `Cargo.toml` |
| Files | `$ATTO_FOREIGN/files/<name>/` |

Set the variables before the program starts. All actors in one program share them, so they share one version of each package too. Go and Rust need them when the program is built.

## Versions

A version alone means exactly that version. A range is written as the package manager writes it: `^4.21` for npm and crates.io, `>=2.32,<3` for PyPI, `[1.2,2)` for Maven. Go has exact versions only. Tags such as `latest`, Git addresses and folders are refused.

The package manager of each ecosystem chooses the versions, because the rules differ. So `npm`, `uv`, `cargo`, `go` or `mvn` must be on the `PATH`, each only if you use its packages.

Python packages must have a wheel for your Python. The lock covers all platforms, from the Python version that wrote it upwards. To choose another, write `python = "3.12"` at the top of the file, and run the program with that Python.

## Atto packages that bring foreign ones

A library can have an `.atto.foreign.toml` too, and it is published with the library. Who uses the library gets those packages. If two libraries need different versions, the install fails and names both. An entry in the project's own file decides.

## Artifactory and other mirrors

```toml
[sources]
npm = "https://artifactory.example.com/artifactory/api/npm/npm-all/"
pypi = "https://artifactory.example.com/artifactory/api/pypi/pypi-all/simple"
crates-io = "https://artifactory.example.com/artifactory/api/cargo/cargo-all/index/"
go-proxy = "https://artifactory.example.com/artifactory/api/go/go-all"
maven = "https://artifactory.example.com/artifactory/maven-all"
```

Only the project's own file can name sources; those in libraries do not count. Never write a password in this file. Logins come from where each tool keeps them: `~/.npmrc`, `~/.cargo/credentials.toml`, the server `central` in `~/.m2/settings.xml`, and `~/.netrc` for PyPI, Go and `[files]`.

## What is safe

- Nothing that was downloaded runs during an install. npm skips install scripts, Python packages come only as wheels, and Cargo, Go and Maven only download. An npm package that needs its install script does not work.
- Every file is checked against a hash in the lock, or in the manifest for `[files]`.
- Signatures are only for packages of the Zed registry. Foreign packages are checked by hash, also when your organization signs its own.
- The package managers work outside the project, so settings in a checkout do not reach them. Zed's own tokens do not reach them either.
- `.zed/foreign` is made again by each install. A failed install leaves none.

## Not there yet

- Other registries, such as NuGet, RubyGems and Hex. A `.zpkg.toml` can list packages of some of them, without what they need themselves.
- `zed tree`, `zed why` and `zed graph` do not show foreign packages.
- `unpack = true` refuses archives with links in them.

## Reproduce the integration check

On a Linux machine with npm, uv, Python 3, Cargo, Go, Maven and a JDK, run `bash scripts/check-atto-foreign.sh target/debug/zed`. The opt-in test downloads public dependencies. It removes the project output, reinstalls in frozen mode, compares the lock bytes and runs a small consumer in each language.

For a scoped Atto edit, foreign installation is now inside the same rollback journal. The frozen receipt profile excludes foreign packages. The native Atto library may use either a project copy or a lock-selected version link.
