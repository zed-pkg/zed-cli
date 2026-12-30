# Planning Atto built-in libraries

Run from a trusted checkout of atto-common-source after its own source audit:

    node src/library-layers.mjs .
    zed attolang layers contracts/library-layers-v1.json --profile core
    zed attolang layers contracts/library-layers-v1.json --profile alloc
    zed attolang layers contracts/library-layers-v1.json --profile std

This read-only command consumes the candidate [v1 inventory](https://github.com/atto-lang/atto-common-source/blob/62e56dff9f4d93e5fc30b145763f19939f8624b7/contracts/library-layers-v1.json). It emits JSON in deterministic dependency-first order with paths relative to that checkout. These are built-in sources, separate from ATTO_PATHS and the registry. No manifest edits, downloads, code execution or compiler flags are involved.

* core selects only freestanding sources. No implicit allocator or hosted capability.
* alloc also selects allocator-aware sources. The platform must explicitly supply the allocator ABI.
* std selects the whole declared inventory, including the legacy hosted stdlib/test.atto entry. The target still needs to approve the requested host capabilities.

The entire declared graph must be valid even when selecting a subset. Unknown or duplicate imports, cycles, upward dependencies, invalid path classifications and forbidden declared capabilities fail. The capability list is the union for the selected profile, not an authorization. The planner does not discover undeclared files, inspect imports in source, or attest artifacts. Run the common-source audit first.

The [freestanding contract](https://github.com/atto-lang/atto-spec/blob/a37ca67490aa21c9ea5ccad0811dcfed49fb30c8/language/freestanding-library-layers-v1.md) is a target. Output stays NOT_EXECUTED. [Platform import parity](https://github.com/atto-lang/atto-platform-conformance/issues/131) requires actual compiler and guest checks. No backend parity, linked-image or ABI proof is implied.

## Reproducing the platform graph check

Use trusted, matched checkouts. The checker imports the platform verifier as JavaScript. Run the source audit above first, then from zed-cli run:

    node scripts/check-atto-profiles.mjs target/debug/zed ../atto-common-source/contracts/library-layers-v1.json ../atto-platform-conformance

The checker compares every selected path, ordering constraint and declared source capability with the inventory and calls the [platform graph verifier](https://github.com/atto-lang/atto-platform-conformance/blob/6b01dac72960acd2431a21ccf738a595c20fff77/lib/atto-library-profiles-v1.mjs). It uses synthetic application roots to cover all selected units. The common-source label `pure` requests no platform capability, `allocator` stays explicit, and `os.stdio` requires `os_io`. Other labels stop the comparison pending an explicit mapping. No actor, Mini or deployment profile is inferred.

### Imports and identity

Under the [static imports v2 target](https://github.com/atto-lang/atto-spec/blob/a37ca67490aa21c9ea5ccad0811dcfed49fb30c8/language/static-imports-v2.md), these are distinct ways to choose a source:

```atto
import namespace math from core.math;
import namespace collections from alloc.collections;
import namespace http from std.http;
import namespace external_http from pkg '@std.network.http';
```

These are syntax examples, not a claim that the inventory supplies every example unit. Quoting a built-in selector does not turn it into a package. The explicit `pkg` form selects a package even when its spelling resembles a built-in. Library identity belongs to the compiler and its trusted source registry. Zed's plan grants no trust based on the spelling of a name.
