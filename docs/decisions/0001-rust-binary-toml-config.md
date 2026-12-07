# 0001 One global Rust binary, configured per repository in TOML

- **Status:** accepted
- **Context:** Repositories worked on by agents need one check runner and merge gate shared across projects; a gate must not come from the branch it judges.
- **Decision:**
  1. vouch is its own Rust crate, installed once per machine with `cargo install --path .` into `~/.cargo/bin`; every repository holds only its `vouch.toml`.
  2. The configuration format is TOML only.
  3. License: MIT.
  4. The command interface is built for agents first: `vouch` alone is the smart run; every command takes `--dir <path>` only as its last argument, for any directory whose repository holds a `vouch.toml`, so a permission rule can allow `vouch <command> --dir *`.
  5. vouch also runs per-file checks (`vouch file <path>...`) for after-edit hooks.
- **Consequences:** no shell wrapper is needed; the binary version, not the branch, decides the gate's logic; agents need one allowlisted command.
