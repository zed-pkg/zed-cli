# Atto package paths

After a frozen Zed install, run `zed attolang paths --json` from the project or a child directory. The result contains sorted invocation-relative roots, a platform-separated value, and the environment names ATTO_PATHS and ORES_PATHS. The legacy alias is `zed oreslang paths`. Without --json the command prints the path list.

A package needs a regular .atto.pkg.toml or a legacy .ores.pkg.toml. Ambiguous markers fail. The .atto.toml configuration file alone cannot establish package identity.

This command reads .zed/paths.json from a trusted local checkout. Store directory symlinks are supported. It does not authenticate package contents or change compiler resolution. A compiler must independently authorize named imports against lock and artifact identities. The current Rust compiler fixture exercises relative imports only.
