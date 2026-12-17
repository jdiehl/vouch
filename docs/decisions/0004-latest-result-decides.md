# 0004 The latest result decides

- **Status:** accepted
- **Context:** A pass counted for as long as the inputs stayed the same, and a later `fail` did not remove it. A flaky check that passed once stayed passed; whoever saw it fail afterwards could still merge.
- **Decision:**
  1. For one check name and fingerprint, the last effective record line in file order decides, not the timestamp. `fail` and `timeout` end a pass; a newer `pass`, `flaky`, `findings` or `covered` restores it. A `covered` line that does not hold is skipped.
  2. `flaky` is one line of a run that passed after a retry, so it is a pass.
  3. A covering entry whose pass has ended no longer covers; `plan` gives the reason `failed after its last pass` (kind `failed`).
  4. `prune` drops a line only when every line of the same check and fingerprint is older than the cutoff, so it never changes the decision.
  5. Audited lines (audit of the landed commits) are not undone by a later `fail`; plain `status <commit>` reports it.
- **Consequences:** a check that is rerun until it passes restores its pass; vouch does not prevent that. A landed commit whose check later fails turns the next audit red unless it was audited before; the remedy is a run of the checks on that commit.
