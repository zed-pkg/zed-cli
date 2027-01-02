# Explicit Atto dependency edits

## Update a manifest and both locks

Select the owning package with `pkg`, `cli`, `app` or `daemon`. The app selector accepts either app filename. The folder may have one or several manifests.

    zed add atto:cli:@acme.net.http@1.4.2
    zed remove atto:cli:@acme.net.http
    zed install --frozen

These commands resolve the whole folder against the configured registry. They check any existing compiler lock against the manager lock, installed packages and vendor files before editing. A stale pair needs a successful `zed install` first.

Zed journals the selected manifest, both locks, project modules, paths index and compiler vendor files together. An error rolls back those files. After interruption, run the command again with the same Zed home for recovery. Registry downloads can remain cached. Avoid concurrent edits from other tools.

This mode is for Atto projects with registry dependencies and optional same-folder library edges. It uses copy mode, with local registry substitution and install permissions disabled. It refuses workspaces, external path overrides, Git submodules, root lifecycle hooks, conformance commands and a competing `.zpkg.toml`.

## Edit a single unlocked manifest offline

With one Atto manifest and no `.zpkg.toml`, `.zpkg.lock` or `.atto.lock`, omit the kind to edit the manifest alone. Run `zed install` separately when ready to resolve.

    zed add atto:@acme.net.http@1.4.2
    zed remove atto:@acme.net.http

## Supported entries

Both modes use the [Atto dependency syntax](https://github.com/atto-lang/atto-spec/blob/main/language/package-dependencies-v1.md).

    [dependencies]
    "@acme.net.http" = "1.4.2"

Only new exact pins and removal of double-quoted keys with exact string pins are supported. Use a standard [dependencies] header. Removing a line also removes its trailing comment. The editor checks the parsed document before replacement. Avoid concurrent edits. Generic commands continue to refuse implicit edits.

Built-in core, alloc and std imports never require package entries. A qualified third-party name ending in one of these words has no authority over the built-in library.

## Run a shared lock end to end

Build the ordinary Zed CLI and both Atto JVM compilers. Pass the absolute classpaths of Java and Graal to the smoke test. Each classpath must include the compiler's own `target/classes` and Maven dependencies.

    bash scripts/check-atto-shared-lock.sh target/debug/zed "$JAVA_CP" "$GRAAL_CP"

The test uses a temporary file registry and a fresh Zed home. It publishes a library, edits a sibling package, performs a frozen reinstall, checks both locks byte for byte and runs the same guest on each compiler. It then changes the installed source and requires both compilers to report `E_PACKAGE_DIGEST`.

## Choose where the compiler reads packages

The default is a portable copy in `.zed/atto`. On Unix, use an installed graph to switch to exact per-user links.

    zed attolang deps
    zed install --frozen
    zed attolang vendor

The first command checks the lock pair and each store digest before updating `.atto.lock`. It creates links under `$ATTO_HOME/deps`, or `~/.atto/deps` by default. Set the same absolute `ATTO_HOME` for Zed and the compiler. A frozen install can restore a missing link without changing the locks. The last command returns to project-local copies. Neither projection command resolves versions. A graph with no external dependencies has no source entries and defaults to copies on its next edit.

This implementation covers Zed registry packages with ordinary three-component names and one source mode per lock. It uses the existing Zed store and its permissions. Protect that store and your Atto home from other writers.

## Resolve a version conflict

When two dependencies require different versions of one registry package, an app, CLI or daemon can select a single exact version for the whole folder.

    [overrides]
    "@acme.net.http" = "2.0.0"

The resolver applies this decision to direct and indirect requests. Zed reports each original requirement and records it under `[[atto_override]]` in `.zpkg.lock`. The compiler lock keeps the original dependency edges and the selected package version. Frozen installation checks the recorded requests against the installed manifests.

Library manifests cannot declare overrides. Conflicting decisions, ranges as override values, attempts to replace local roots and unused names fail. Review API compatibility before selecting a version outside a package's declared requirements.

## Validate folders with several packages

A library, CLI, app and daemon can share a folder and a lock. Each program needs its own nonempty `[source].roots`. Roots cannot overlap, and the main entrypoint must belong to its manifest. The library receives the files outside the program roots unless it declares its own roots too.

Run `zed validate` before installation. To compare the CLI and both compiler readers on the [15 shared specification cases](https://github.com/atto-lang/atto-spec/blob/6b4dae81f8e736251bcd98c85d5127ed1c8413db/conformance/several-packages-v1.json), use Python 3.10 or later and both compiler classpaths.

    python3 scripts/check-atto-owners.py target/debug/zed "$JAVA_CP" "$GRAAL_CP"

## Run the frozen graph through Graal Native Image

Build the Graal CLI with the `native-aot` Maven profile in `atto-source.graal` and verify its component version. Run the following on Linux from the Zed checkout.

    bash scripts/check-atto-shared-lock.sh target/debug/zed --graal-native /path/to/target/ores-aot

The test requires an AOT build and invokes the native CLI for each guest run. It checks vendor copies, repair of a missing dependency link, a changed root override and rejection of modified vendor source. An AOT runtime can still interpret guest code. This run measures package loading and execution in the native runtime, independently of the two JVM classpaths.
