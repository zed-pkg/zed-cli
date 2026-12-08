# Expose target-aware foreign dependency installation

Status: proposed; implementation and execution pending.

Propose add --jvm and add --dotnet, install --target and frozen mode, subject to existing CLI conventions. Emit versioned compiler input manifest; no compiler-side network fallback. Fail closed on missing or mismatched artifacts.

## Acceptance

- Add positive and negative automated tests for the contract above.
- Verify compatibility with existing grammar or package schema before adoption.
- Record actual execution evidence; do not count skipped tests.
