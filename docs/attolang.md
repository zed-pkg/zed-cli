# Atto package paths

After a frozen Zed install, run `zed attolang paths --json` from the project or a child directory. `value` lists the absolute folders of the installed packages, in the form that the Atto spec sets for the environment variable `ATTO_PATH`. No compiler reads that variable yet: the Java one reads `ATTO_PATHS`, and older tools read `ORES_PATHS`. `paths` has the same folders relative to where you run the command. The legacy alias is `zed oreslang paths`. Without --json the command prints only the value:

```sh
export ATTO_PATH="$(zed attolang paths)"
```

A package needs a regular .atto.pkg.toml or a legacy .ores.pkg.toml. Ambiguous markers fail. The .atto.toml configuration file alone cannot establish package identity.

This command reads .zed/paths.json from a trusted local checkout. Store directory symlinks are supported. It does not authenticate package contents or change compiler resolution. A compiler must independently authorize named imports against lock and artifact identities. The current Rust compiler fixture exercises relative imports only.
