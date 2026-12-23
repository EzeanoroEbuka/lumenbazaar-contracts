# Validation repairs for the merged development branch

Full validation of issues #144–#147 exposed syntax and integration damage already
present in development commit `795f5ea`. The tooling fixes are accompanied by a
shared prerequisite repair so their required checks can run.

- Close the interrupted cap-proposal, cap-query, event and storage definitions.
- Remove duplicated imports introduced by overlapping feature merges.
- Restore nine interleaved test bodies from the original feature commits:
  `1695404` (asset minimum), `69c943d` (seller exposure), `7a752d7` (buyer limit),
  `c5fa5c8` (seller limit), `ac903e0` (cap reduction), and `45ae985` (creation pause).
- Preserve every error code in the checked-in interface (1–37), including
  `CreationPaused = 36` and `OperationalStateUnchanged = 37`. Allocate unique
  codes 38–49 to the additional, previously unbuildable merged features instead
  of allowing multiple meanings for the same error code.
- Use LF for repository source files so the pinned Unix-newline formatting rule
  works on Windows checkouts as well as Linux CI.

## December 2026 build repair

Development commit `da66005` did not compile (37 errors in `upto-session`, one in
`policy-wallet-example`), so no lint, test or WASM check could run. The repair keeps
contract behavior and changes only what the toolchain or existing gates require:

- `get_immutable_session_terms_digest` and `get_open_session_age_distribution` exceed
  Soroban's 32-character function-name limit. They are now `get_session_terms_digest`
  and `get_session_age_distribution`.
- `AdminRotationStatus` used named-field variants, which `#[contracttype]` rejects. It is
  now `NoProposal`, `Active(AdminRotation)` or `Expired(AdminRotation)`.
- `get_storage_ttl_health` called the test-only `get_ttl` API. A contract cannot read its
  own remaining TTL, so the unbuildable query and its type were removed.
- Five `unwrap()` calls in `policy-wallet-example` became explicit branches.
- Interleaved test bodies, duplicated literals and duplicated idempotency keys were
  reduced to one coherent version, and the orphaned fuzz modules were declared again.

Some tests had never run and disagreed with the contract. They were corrected, not the
contract: `extend_ttl` renews a session but not its idempotency record, because the
session does not store that key; address validation needs a contract frame; and lowering
a policy cap requires lowering its per-asset limits. Six additive `DataKey` variants were
introduced after the layout 3 storage corpus was locked. The corpus test now lists them
explicitly instead of changing the locked artifact.

## Windows native validation

Test-enabled Soroban dependencies exceed Windows' 65,535 DLL export-ordinal limit
when Cargo also emits a native `cdylib`. Local Windows native checks temporarily
select `rlib` in the three contract manifests, run the complete test or lint
command, and restore the original manifests. No test or contract source is
excluded. The repository retains `cdylib` because Stellar CLI uses that setting
to discover release contracts. WASM, generated artifacts and release checks run
with the original manifests. Linux CI must still run on the submitted commit;
Windows validation does not claim to replace that platform check.

These repairs do not authorize deployment or replace maintainer review. Historical
deployment manifests and the v2 release baseline remain unchanged. Regenerated
current specifications, bindings and event fixtures must be reviewed alongside
the restored source. Existing v2 sessions must continue to use the replacement
routing described in `artifacts/interface/migrations/v2-to-v3.json`.

The [budget proposal](wasm-size-reviews/2026-10-22-merged-features.md) records
the cost of the previously merged features, fresh measurements, retained
headroom and pending maintainer approval. It does not claim prior review.
