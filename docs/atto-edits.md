# Explicit Atto dependency edits

In a directory with one Atto manifest and no .zpkg.toml, .zpkg.lock or .atto.lock, run:

    zed add atto:@acme.net.http@1.4.2
    zed remove atto:@acme.net.http

These commands edit only the local manifest. Run `zed install` separately to resolve dependencies. Existing locked projects need a coordinated lock update and are refused. Do not delete locks to work around this guard. No network or registry is required for edits.

The prefix selects the CLI operation. The manifest uses the Atto [package dependencies](https://github.com/atto-lang/atto-spec/blob/main/language/package-dependencies-v1.md) syntax:

    [dependencies]
    "@acme.net.http" = "1.4.2"

Only new exact pins and removal of double-quoted keys with exact string pins are supported. Use a standard [dependencies] header. Removing a line also removes its trailing comment. The editor checks the parsed document before replacement. Avoid concurrent edits. Generic commands continue to refuse implicit edits.

Built-in core, alloc and std imports never require package entries. A qualified third-party name ending in one of these words has no authority over the built-in library.
