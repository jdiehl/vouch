# 0003 Build harness: no bash gate, Sonnet builds, Opus reviews, prompts auto-rejected

- **Status:** accepted
- **Context:** vouch replaces the bash gate of the agentic-project-setup skill, so installing that gate here would build what is being replaced.
- **Decision:**
  1. The skill's gate scripts and git hooks are not installed. Until vouch gates its own repository (end of M2), `scripts/check` runs `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test`, and the orchestrator lands a branch only when `scripts/check-log` reports its tree as passed and an Opus review approved it.
  2. Implementation agents always run on Sonnet, reviews always on Opus; no Opus builder.
  3. Every permission prompt, of the main session and of agents, is rejected by a `PermissionRequest` hook; commands that need to run outside the sandbox go to the user as exact commands.
  4. The build of M1–M3 runs autonomously; it stops only on a real blocker.
- **Consequences:** `main` is protected by discipline, not by hooks, until M2; the interim scripts are deleted once `vouch.toml` gates this repository.
