# Frozen Go exclusions

For standalone go.mod projects declaring Go 1.16 or newer, Zed accepts up to 32 unique exact exclude entries. Single directives and parenthesized blocks work.

```go
module example.com/consumer

go 1.21

require github.com/mattn/go-colorable v0.1.14

exclude golang.org/x/sys v0.6.0
```

In this graph go-isatty requires x/sys v0.6.0 and go-colorable requires x/sys v0.29.0. Zed skips the excluded requirement before downloading its manifest. The surviving version still needs trusted go.sum checksums. Zed forwards the exclusions to the isolated offline build and leaves project manifests unchanged.

This frozen profile rejects a direct pin that is also excluded. If exclusion removes every reachable requirement for a referenced path, supply a permitted explicit requirement. Zed never infers one from spare go.sum entries. Exclusions in workspace members and dependency manifests remain unsupported, as do replace directives.
