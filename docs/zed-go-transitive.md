# Frozen transitive Go profile

Zed supports a bounded full module graph in addition to leaf modules. Run `zed install --ecosystem go` from a standalone project with reviewed go.mod and go.sum files. To install an explicitly required command from the verified cache, add `--go-offline --install-bin` followed by its package path.

Zed verifies every reachable go.mod against the input go.sum before parsing its requirements. It visits each module and version pair once, including versions later superseded, and selects the highest supported semantic version per module path. Only the selected archives are fetched and verified. Commands must retain their exact root requirement and have one unambiguous module owner. The compiler runs with the selected versions in a temporary manifest and the verified file proxy. The project manifests remain unchanged.

This profile accepts stable vX.Y.Z releases and pinned pseudo-versions of the forms `vX.0.0-YYYYMMDDhhmmss-abcdef012345` and `vX.Y.Z-0.YYYYMMDDhhmmss-abcdef012345` (Z positive) with module, go and require directives. It does not implement Go 1.17 graph pruning. A project may therefore need extra historical go.mod checksums. It rejects graphs that reference the main module, exceed 64 modules, 128 path-version pairs or 1,024 requirements, or require unsupported syntax. Private sources, replace/exclude, prerelease-based pseudo-versions and cgo remain unsupported. Only trusted public package graphs should be used.

In a checkout of this repository, run `cargo build --locked --bin zed-go` and then `bash scripts/check-zed-go-mvs.sh --build` to exercise real multi-module selection, superseded checksums, corrupted pins and offline command execution.

Zed validates timestamp syntax and compares releases and pseudo-versions during restore. The trusted go.sum supplies content identity. Zed does not check VCS ancestry or commit time. The add command still requires stable versions.

## External commands in a Go workspace

Run `zed install --ecosystem go --go-offline --install-bin <command-path>` from the directory containing go.work with a warm cache. Omit --go-offline to populate it. The workspace go directive must be at least 1.18 and cover each member. Up to 32 direct child directories can be listed with `use ./app` or a use block. Zed checks both member go.sum files and go.work.sum, rejects conflicting hashes and expands all required versions before selecting a shared build list. The project files remain read-only.

This profile restores external dependencies and builds explicitly required external commands. It rejects local module edges, a root go.mod, symlinked members, replacements and toolchain directives. Automatic ecosystem selection still requires an explicit choice at workspace roots.
