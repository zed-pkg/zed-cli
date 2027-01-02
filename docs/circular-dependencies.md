# Circular dependency resolution

## Identity and termination

The recursive resolver treats the active provenance path as version-qualified
coordinates: `org/name@version`. When a dependency points back to a coordinate
already on that active path, the edge is a **back-edge**. Zed records the
constraint but does not propagate dependencies through that edge a second time.
This is what prevents recursive mirror trees and stack growth.

For a compatible cycle such as:

```text
A@1.0.0 -> B@1.0.0 -> A@1.0.0
```

resolution selects each coordinate once, downloads each content hash at most
once, and later materializes the selected package from the canonical
content-addressed store. Symlink mode points the project at that canonical
materialization; it does not copy `A/B/A/B/...` into nested directories.

## The warning

An install prints a line for each cycle among the chosen versions, on stderr,
and then goes on:

```text
warning: circular dependency: @acme.net.ping@1.0.0 -> @acme.net.pong@1.0.0 -> @acme.net.ping@1.0.0
```

Every package on a cycle is on one of these lines. A cycle is printed once,
however many paths lead into it, and after five of them only their number
follows. `zed install --frozen` prints the same.

A note follows that such packages cannot be published.

## Publishing

Packages on a cycle work on your computer: they install, and Atto compilers
accept them with a warning. They cannot be published, because no one of them
can be released or checked alone. `zed publish` looks for cycles before it
uploads anything, also with `--dry-run`:

```text
error: @acme.net.pong@1.0.0 cannot be published: packages that depend on each other are not accepted.
Circular dependencies found:
  @acme.net.ping@1.0.0 -> @acme.net.pong@1.0.0 -> @acme.net.ping@1.0.0
Move what they share into a package of its own, or make them one package.
```

- It follows every dependency down to the last one, through the newest versions
  that fit, and through path dependencies and workspace members that are not
  published yet. So already the first package of a cycle is refused when the
  others are in folders next to it.
- A cycle far down counts too, even when the package itself is not on it.
- Every package on a cycle is on one of the lines. All possible ways round are
  not listed, because there can be very many.
- A package that leads to more than 400 dependencies is refused, because so many
  cannot be checked.
- When the registry cannot be reached, a warning names what was not checked.

zpkg.net checks the same again, with the same test cases
(`tests/fixtures/circular-publish-v1.json`), because an upload can come from
another program. It cannot see packages that are not published yet, so there the
package that closes the cycle is refused. When a registry answers 403, 409 or
422, `zed publish` stops with its reason and does not put the package on GitHub
instead.

## Same package at different versions

The dependency-graph wire contract in `zed-interfaces` already identifies nodes
by registry, organization, name, and exact version, so it can represent:

```text
A@1 -> B@1 -> A@2 -> B@0 -> A@2
```

The current `.zpkg.lock` v1 and project materialization layout are still keyed
by `org/name`, however. They therefore cannot persist two selected versions of
the same coordinate without ambiguity. Until the lock/materialization migration
lands, such a graph fails deterministically with both version-qualified
provenance paths; it is never silently flattened to one version and never
expanded recursively on disk.

The migration must be contract-first:

1. persist exact graph nodes and edges using the existing
   `zpkg/dependency-graph/v1` identity;
2. address canonical project graph nodes by immutable artifact digest;
3. create dependency-local symlinks between graph nodes rather than copying
   package trees;
4. expose only direct roots at the consumer's `zed_modules/` boundary; and
5. make frozen replay restore the exact graph without re-solving.

## Regression matrix

The in-repository tests cover compatible two-node cycles, self-cycles with an
acyclic tail, 64-node rings, multiple roots entering one cycle, warm-store
idempotency, deterministic divergent-version rejection, bounded diagnostics,
the warning and its path, and absence of lock/module mutation when resolution fails.
