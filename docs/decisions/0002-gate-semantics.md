# 0002 Gate semantics: judging config, flaky checks, needs, bootstrap

- **Status:** accepted
- **Context:** The brief left five open questions about how the gate judges a branch.
- **Decision:**
  1. A branch is judged by both configs: every non-manual check of the protected branch's config and of the branch's own config must have a pass for its fingerprint, each with its own definition. A branch can add or tighten a check, not drop one.
  2. Flaky checks: `retries = 0` by default, configurable per check; a pass after a retry counts and is shown and logged as `flaky`.
  3. The exact output lines, the `--json` schema and the event-log format are fixed in the spec before the output code is written.
  4. `needs` is not in v1; only `after` orders checks.
  5. No bootstrap special case: with per-check fingerprints, the first merge needs one full run; `vouch hooks install` says so.
- **Consequences:** removing a check takes two steps (drop it on the protected branch first); the config of the protected branch must be readable from its commit (`git show`), not from the checkout.
- **Exception:** a check that is one file of a glob (`docs/plan/future.md`, item 7) is dropped in one step by deleting the file, because the check is the file and the deletion shows in the diff.
