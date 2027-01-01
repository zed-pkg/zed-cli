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

For Atto projects a note follows. The Atto specification does not allow cycles
between packages, so the packages install but a compiler can refuse to build
them with `E_PACKAGE_CYCLE`.

## Releasing packages of a cycle

- A registry may refuse the version that closes a cycle. `zed publish` then
  stops with the registry's reason, and does not put the package on GitHub
  instead. The same holds for every 403, 409 and 422 answer.
- The first package cannot be installed until the others are published too.
- With exact versions, as Atto libraries must have, no package of the cycle can
  be released alone: the others still name its old version. Release them all
  together, with versions that name each other.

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
