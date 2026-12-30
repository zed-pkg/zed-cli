# Frozen transitive Go profile

The Go helper now supports a bounded full module graph in addition to leaf modules. Run python3 scripts/zed-go.py from a standalone project with reviewed go.mod and go.sum files. To install an explicitly required command from the verified cache, invoke the same helper with --offline --install followed by its package path.

Zed verifies every reachable go.mod against the input go.sum before parsing its requirements. It visits each module and version pair once, including versions later superseded, and selects the highest numeric stable version per module path. Only the selected archives are fetched and verified. Commands must retain their exact root requirement and have one unambiguous module owner. The compiler runs with the selected versions in a temporary manifest and the verified file proxy. The project manifests remain unchanged.

This profile accepts stable vX.Y.Z releases with module, go and require directives. It does not implement Go 1.17 graph pruning. A project may therefore need extra historical go.mod checksums. It rejects graphs that reference the main module, exceed 64 modules, 128 path-version pairs or 1,024 requirements, or require unsupported syntax. Workspaces, private sources, replace/exclude, pseudo-versions and cgo remain unsupported. Only trusted public package graphs should be used.

Run bash scripts/check-zed-go-mvs.sh --build to exercise real multi-module selection, superseded checksums, corrupted pins and offline command execution.
