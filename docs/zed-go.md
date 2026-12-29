# Frozen Go command installation

From a trusted standalone project containing go.mod and independently reviewed go.sum, run the repository's Python 3 helper on Linux.

```sh
python3 /path/to/scripts/zed-go.py
python3 /path/to/scripts/zed-go.py --offline --install github.com/joho/godotenv/cmd/godotenv
```

The first command obtains public module archives and manifests directly from proxy.golang.org into .zed-go-cache. The second verifies them again and builds the requested command with a local Go toolchain using a fresh temporary file proxy. It publishes the executable under zed-go-bin without replacing existing files. The helper leaves the input manifests unchanged. Keep the working directory private and exclude the two output directories from version control.

The trust anchor is the input go.sum. Both archive and go.mod h1 sums are mandatory. No sum database lookup is performed. Only explicitly listed leaf modules with stable vX.Y.Z versions and matching embedded go.mod are supported. Private sources, redirects, workspaces, replace/exclude, transitive selection, pseudo-versions and cgo are outside this profile. Go performs compilation. Build only trusted packages.
