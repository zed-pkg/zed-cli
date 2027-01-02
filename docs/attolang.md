# Atto packages

`zed install` in a folder with an Atto manifest installs the packages that the manifest names, and then writes `.atto.lock` for the compiler. After that, a compiler that supports [package dependencies v1](https://github.com/atto-lang/atto-spec/blob/main/language/package-dependencies-v1.md) builds the project without extra options. Today that is the Java one.

- `.zpkg.lock` decides the versions. `.atto.lock` is generated from it, holds its digest, and lists every package with its folder and the digest of its files. Commit both files.
- The compilers read only real folders inside the project, so the packages are copied to `.zed/atto`. Do not commit that folder. `zed install --frozen` makes it again, and fails if a committed `.atto.lock` does not match.
- `zed install` fails when no compiler could use the result. Examples are a dependency that comes from a local folder instead of the registry, a project without a full name or a version, and a package with a file name that the specification does not allow. It then removes `.zed/atto`, so that nothing unchecked can be built.
- When a `.zpkg.toml` describes the project and the Atto manifest next to it cannot be read, Zed writes no `.atto.lock`.
- A project whose packages all come from path dependencies needs no `.atto.lock`.

## Package paths

After a frozen Zed install, run `zed attolang paths --json` from the project or a child directory. `value` lists the absolute folders of the installed packages, in the form that the Atto spec sets for the environment variable `ATTO_PATH`. No compiler reads that variable yet: the Java one reads `ATTO_PATHS`, and older tools read `ORES_PATHS`. `paths` has the same folders relative to where you run the command. The legacy alias is `zed oreslang paths`. Without --json the command prints only the value:

```sh
export ATTO_PATH="$(zed attolang paths)"
```

A package needs a regular .atto.pkg.toml or a legacy .ores.pkg.toml. Ambiguous markers fail. The .atto.toml configuration file alone cannot establish package identity.

This command reads `.zed/paths.json`, and prints a folder only if it is what the project uses: the package and version in `.zpkg.lock` with the same files as in the Zed store, or a local folder that the project uses by path. It stops with an error for anything else, and when a package calls itself something else in its Atto manifest than the name it was installed by. After a change to a local folder that was copied and not linked, run `zed install` again. The command does not change compiler resolution. A compiler must independently authorize named imports against lock and artifact identities. The current Rust compiler fixture exercises relative imports only.
