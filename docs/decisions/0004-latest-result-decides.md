# 0004 The latest result decides

- **Status:** accepted
- **Context:** A pass counted for as long as the inputs stayed the same, and a later `fail` did not remove it. A flaky check that passed once stayed passed; whoever saw it fail afterwards could still merge.
- **Decision:**
  1. For one check name and fingerprint, the last effective record line in file order decides, not the timestamp. `fail` and `timeout` end a pass; a newer `pass`, `flaky`, `findings` or `covered` restores it. A `covered` line that does not hold is skipped.
  2. `flaky` is one line of a run that passed after a retry, so it is a pass.
  3. A covering entry whose pass has ended no longer covers; `plan` gives the reason `failed after its last pass` (kind `failed`).
  4. `prune` drops a line only when every line of the same check and fingerprint is older than the cutoff, so it never turns a missing entry into a pass (groups are judged one by one, so pruning a covering check's old pass can make an entry it covers missing).
  5. A failure of a run is not undone by a `covered` line of the same run: no `covered` line is written for a check name and fingerprint whose own command ended `fail` or `timeout` in it.
  6. Audited lines (audit of the landed commits) are not undone by a later `fail`; plain `status <commit>` reports it.
- **Consequences:** a check that is rerun until it passes restores its pass, also when the later pass comes from the same run; vouch does not prevent that. This is accepted on purpose (user, 2026-12-17): otherwise flaky tests would block progress. A landed commit whose check later fails turns the next audit red unless it was audited before; the remedy is a run of the checks on that commit.
