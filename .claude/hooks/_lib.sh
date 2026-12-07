# Sourced by the hooks in this directory (not a hook itself).
#  - hook_cmd: the Bash command of a PreToolUse payload with its data parts
#    (heredoc bodies, quoted strings) removed, so patterns only see shell syntax.
#  - hook_project_tree: accept a directory only if it is in this project's
#    main checkout or one of its git worktrees. Hooks run outside the sandbox,
#    so they must never execute a script from any other repository.
#  - hook_dry: test seam (KF_HOOK_DRY_RUN=1, used by scripts/test-hooks).

# jq programs live in variables: bash 3.2 (macOS) misparses these quotes inside $(...).
# $q is a single quote, passed in so the programs can stay single-quoted.
# base: join line continuations, replace each heredoc (operator, tag and
# body) by <<H, so a rule still sees that a heredoc is there.
_hook_jq_base='(.tool_input.command // "")
  | gsub("\\\\\n"; " ")
  | gsub("<<-?[ \t]*[\($q)\"]?(?<t>[A-Za-z_]+)[\($q)\"]?(?:.|\n)*?\n[ \t]*\\k<t>"; "<<H")'
# s: single-quoted strings become Q. Double-quoted strings and escaped
# characters stay (variables expand inside double quotes).
_hook_jq_s="$_hook_jq_base"'
  | gsub("(?<d>\\\\.|\"(?:\\\\.|[^\"\\\\])*\")|\($q)[^\($q)]*\($q)"; .d // "Q")'
# x: like s, with escaped characters removed (\$ is not an expansion).
_hook_jq_x="$_hook_jq_s"'
  | gsub("\\\\."; "")'
# b: double-quoted strings and escaped characters become Q too: only shell
# syntax is left (an escaped \| is not a pipe).
_hook_jq_b="$_hook_jq_s"'
  | gsub("\\\\.|\"(?:\\\\.|[^\"\\\\])*\""; "Q")'

# hook_cmd <s|x|b> <payload-json>
hook_cmd() {
  local prog
  case "$1" in
    s) prog="$_hook_jq_s" ;;
    x) prog="$_hook_jq_x" ;;
    b) prog="$_hook_jq_b" ;;
    *) return 1 ;;
  esac
  printf '%s' "$2" | jq -r --arg q "'" "$prog" 2>/dev/null
}

# The project these hooks belong to.
hook_project_dir() {
  if [ -n "${CLAUDE_PROJECT_DIR:-}" ]; then
    printf '%s' "$CLAUDE_PROJECT_DIR"
  else
    (cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
  fi
}

# Absolute path of the git directory shared by a checkout and its worktrees.
_hook_common_dir() {
  (
    cd "$1" 2>/dev/null || exit 1
    c="$(git rev-parse --git-common-dir 2>/dev/null)" || exit 1
    [ -n "$c" ] || exit 1
    cd "$c" 2>/dev/null || exit 1
    pwd -P
  )
}

# hook_project_tree <dir>: print the top level of the git tree <dir> is in and
# return 0 if that tree is the project's main checkout or one of its worktrees;
# print nothing and return 1 otherwise (no git tree, or another repository).
hook_project_tree() {
  local top mine theirs
  [ -n "${1:-}" ] || return 1
  top="$(git -C "$1" rev-parse --show-toplevel 2>/dev/null)"
  [ -n "$top" ] || return 1
  mine="$(_hook_common_dir "$(hook_project_dir)")"
  theirs="$(_hook_common_dir "$top")"
  [ -n "$mine" ] && [ "$mine" = "$theirs" ] || return 1
  printf '%s\n' "$top"
}

# hook_dry <hook> <decision>: in a dry run, print the decision; return 0 only then.
hook_dry() {
  [ "${KF_HOOK_DRY_RUN:-}" = 1 ] || return 1
  printf '%s: %s\n' "$1" "$2"
}
