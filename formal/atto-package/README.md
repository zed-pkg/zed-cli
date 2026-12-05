# AttoLang / Zed package safety extension

This separate model complements, and does not replace, `formal/review-procedure/model.py` or the in-flight native AttoLang bridge (zed-cli PR #543).

- `two_writer_model.cjs`: deterministic bounded exploration (12 transitions, two writers, matching/tampered downloads, crash during staging, immutable-store race, frozen install).
- `package_safety.atto`: **AttoLang source-level predicates** for digest/provenance/frozen-install/publish admission. It is not compiled or executed by the Node workflow.
- `atto-package-safety.yml`: executes the bounded model on affected PRs. A green run is **not** proof of compiler/runtime parity or an arbitrary number of installers.

Safety: no tampered artifact enters the canonical store; a project link points only at a committed matching store entry; a racing second writer cannot overwrite it; a crashed writer's staging is discarded. The model requires positive and negative witnesses and attempts three deliberate invariant mutations.

Next refinement gates before claiming first-class AttoLang support:
1. Land or reconcile zed-cli #543's real `.atto`/manifest/root-alias handling; test `.ores.pkg.toml` root compatibility and `.zpkg.toml` package identity.
2. Reproduce model schedules against Rust store transaction APIs and actual temporary filesystems, including symlink attacks and power-loss boundaries.
3. Compile and run this exact `.atto` policy on each supported AttoLang backend, with exact head, executed CI steps and independent review.
4. Exercise install/offline/frozen/publish from a real AttoLang consumer, with immutable hashes and signed provenance receipts.

## Complete finite reachability (Rust)

`two_writer_model.rs` independently expresses the existing two-writer transition relation using typed states and actions. The test harness checks the historical depth-12 counts (302 states, 1,239 edges), then explores to queue exhaustion (expected 320 states, 1,408 edges, maximum shortest-path depth 15). A separate action contract verifies each edge's precondition and exact poststate, including nonacting writer preservation, immutable-store monotonicity, and link validity. Five forged edges must be rejected. The Node model remains a historical reference.

Run `rustc --edition=2021 --test -D warnings formal/atto-package/two_writer_model.rs -o /tmp/atto-model && /tmp/atto-model`. CI checks exact source HEAD and executes both models. Counts are regression expectations; new-head execution must be verified before promotion. This establishes finite abstraction safety only; independent provenance, multi-slot behavior, filesystem durability, production refinement and compiler execution remain outside the model.

## Concrete store witnesses

`tests/atto_store_refinement.rs` calls the real `Store::add_artifact` on temporary gzip/tar files with computed SHA-256 identities. It checks tampered-before-valid, valid-before-tampered, simultaneous valid/tampered, and simultaneous valid/valid writers, including exact published payload bytes and rejection without a committed slot. The concurrent tests sample actual thread schedules; they do not exhaust the filesystem interleavings or prove crash durability. The separate CI job must execute `cargo test --locked --test atto_store_refinement`; a dependency-admission or build failure is not a witness pass. No lockfile, production algorithm, or release gate is changed.
