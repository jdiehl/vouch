# Sourced by the scripts/test-* files: the results, a throwaway directory, git
# for fixtures. A test script ends with `finish`. Option -q prints failures and
# the summary only.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
quiet=0
[ "${1:-}" = "-q" ] && quiet=1
# The folder's name starts kf-test.: scripts/check honours a stub only below one.
tmp="$(mktemp -d "${TMPDIR:-/tmp}/kf-test.XXXXXX")" || exit 1
tmp="$(cd "$tmp" && pwd -P)" || exit 1
trap 'case "$tmp" in /*/kf-test.?*) [[ "${tmp##*/}" == kf-test.?* ]] && rm -rf "$tmp" ;; esac' EXIT
pass=0
fail=0

ok() {
  pass=$((pass + 1))
  [ "$quiet" = 1 ] || printf 'ok    %s\n' "$1"
}
bad() {
  fail=$((fail + 1))
  printf 'FAIL  %s\n      %s\n' "$1" "$2"
}
has() { # has <label> <output> <expected line>
  if grep -qxF -- "$3" <<<"$2"; then ok "$1"; else bad "$1" "missing line: $3; output: ${2//$'\n'/\\n}"; fi
}
hasnot() { # hasnot <label> <output> <text>
  if grep -qF -- "$3" <<<"$2"; then bad "$1" "unexpected text: $3; output: ${2//$'\n'/\\n}"; else ok "$1"; fi
}
# run_groups <name>...: runs the functions group_<name> side by side, then
# counts and prints their lines in order. A group that stops before its end
# (a crash, an exit) fails: its later cases did not run. A name without its
# function fails too, so a misspelled list does not skip groups unseen.
run_groups() {
  local gr l rc end pids=() i=0
  for gr in "$@"; do
    (
      quiet=0
      declare -F "group_$gr" >/dev/null || { printf 'FAIL  group %s\n      there is no function group_%s\n' "$gr" "$gr" && exit 1; }
      "group_$gr"
      echo "end of group $gr"
    ) >"$tmp/out.$gr" 2>&1 &
    pids+=("$!")
  done
  for gr in "$@"; do
    wait "${pids[$i]}"
    rc=$?
    i=$((i + 1))
    end=0
    while IFS= read -r l; do
      case "$l" in
        "end of group $gr") end=1 && continue ;;
        "ok "*) pass=$((pass + 1)) && [ "$quiet" = 1 ] && continue ;;
        FAIL*) fail=$((fail + 1)) ;;
      esac
      printf '%s\n' "$l"
    done <"$tmp/out.$gr"
    [ "$end" = 1 ] && [ "$rc" = 0 ] || bad "group $gr ran to its end" "exit $rc: it stopped early, its later cases did not run"
  done
}
# g: git with a fixed identity and no signing, for fixture repositories.
g() { git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false -c init.defaultBranch=main "$@"; }
finish() {
  printf '%s: %d passed, %d failed\n' "$(basename "$0")" "$pass" "$fail"
  [ "$fail" -eq 0 ]
}
