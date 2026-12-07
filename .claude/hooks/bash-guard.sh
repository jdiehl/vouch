#!/usr/bin/env bash
# PreToolUse(Bash): reject command shapes that trigger a permission prompt even
# in a sandboxed auto-mode session. Runs before the permission step, also for
# subagents. Exit 2 + stderr blocks the call and tells Claude the form to use.
# Conservative on purpose: anything not clearly matched passes.
# Copied from the agentic-project-setup skill; changed: vouch is an excluded command.
set -uo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/_lib.sh"

# Commands listed in sandbox.excludedCommands (keep in sync with user settings),
# with an optional path in front (/usr/bin/git, ./scripts/check).
path='([^[:space:];&|()]*/)?'
excluded="${path}git|${path}vouch|${path}scripts/check"

reject() { printf 'bash-guard: %s\n' "$1" >&2; exit 2; }
has() { printf '%s' "$2" | grep -Eq -- "$1"; }

input="$(cat)"

# The Bash tool's allowed_domains parameter removes auto-approval, even for a
# host that is already on the allowlist.
domains='.tool_input.allowed_domains | type == "array" and length > 0'
printf '%s' "$input" | jq -e "$domains" >/dev/null 2>&1 &&
  reject 'the allowed_domains parameter prompts the user. Run the command without allowed_domains; if a host is then denied, stop and hand back: a new host is the user'"'"'s decision.'

# s: heredoc bodies and single-quoted strings removed (double quotes stay:
# variables expand there). x: s without escaped characters. b: shell syntax only.
s="$(hook_cmd s "$input")"
[ -n "$s" ] || exit 0
x="$(hook_cmd x "$input")"
b="$(hook_cmd b "$input")"
[ -n "$b" ] || exit 0

# Command position (grep also anchors ^ at each line), also after then, do,
# else and !, then optional wrappers. wrap_cmd leaves xargs out: xargs passes
# lines as arguments, so "| xargs python3" reads no program from the pipe.
start='(^|;|&|\||\(|\{)[[:space:]]*((then|do|else|!)[[:space:]]+)*'
wrap_cmd='((env|time|command|exec|nohup|timeout[[:space:]]+[0-9]+(\.[0-9]+)?[smhd]?)[[:space:]]+)*'
wrap='((env|time|command|exec|nohup|xargs|timeout[[:space:]]+[0-9]+(\.[0-9]+)?[smhd]?)[[:space:]]+)*'
compound=0
has '(;|&&|\||(^|[^>&])&[[:space:]]*[^>&[:space:]])' "$b" && compound=1
[ "$(printf '%s\n' "$b" | grep -c '[^[:space:]]')" -gt 1 ] && compound=1

has "${start}[A-Za-z_][A-Za-z0-9_]*\\+?=" "$b" &&
  reject 'variable assignment in front of a command (X=... cmd) prompts the user. Write the literal value into the command, or put environment setup into a script under scripts/.'

[ "$compound" = 1 ] && has "${start}cd([[:space:]]|\$)" "$b" &&
  reject '"cd" in a compound command prompts the user. Use a directory flag (git -C, pnpm --dir, go -C, npm --prefix, make -C) or absolute paths.'

has "${start}${wrap}eval([[:space:]]|\$)" "$b" &&
  reject '"eval" prompts the user. Run the command directly.'

# A polling loop costs a turn per look and may outlive the check it waits for.
has "${start}(until|while)[[:space:]]" "$b" && has '(^|[^[:alnum:]_.-])sleep([[:space:];&|)]|$)' "$b" &&
  reject 'a polling loop (until or while with sleep) is not allowed. Wait in the foreground with a longer timeout, or run it in the background and wait for the completion notice.'

# GNU -i / -i.bak / --in-place, BSD -I, combined flags (-ni, -Ei).
has '(^|[^[:alnum:]_.-])sed[[:space:]]([^;|&]*[[:space:]])?(-[A-Za-z]*[iI]|--in-place)' "$b" &&
  reject '"sed -i" prompts the user and skips the after-edit check. Change files with the Edit/Write tools.'

# Inline interpreter code: the program is text in the command (python -c,
# node/ruby/perl -e, node -p) or comes from a heredoc, here-string, "-",
# /dev/stdin or a pipe; stdin redirected from a file (< y.py) is allowed: the
# file was written first. The options before the first other word are scanned
# (opt_*): a word after the script path or module name belongs to that
# program. Quoted text is Q in $b and a heredoc is <<H, so text of another
# program never matches.
w='[^[:space:];&|()<>]'
e='(Q|[[:space:];&|)]|$)'
opt_py='(-[WX][[:space:]]*'"$w"'+|-[A-Zabd-ln-z]+|--[A-Za-z-]+(='"$w"'*)?)'
opt_node='(-[rC][[:space:]]+'"$w"'+|--(require|import|loader|experimental-loader|conditions|input-type)[[:space:]]+'"$w"'+|-'"$w"'*)'
opt_ruby='(-[Ir][[:space:]]+'"$w"'+|-'"$w"'*)'
opt_sh='([-+][A-Za-z]*o[[:space:]]+'"$w"'+|[-+]'"$w"'*)'
stdin_w='[[:space:]]+(-|/dev/stdin|/dev/fd/0)'
# The program word is stdin and stdin is not a file (nothing redirected, or
# a pipe in front), or no program word and a heredoc or here-string follows.
from_stdin="(${stdin_w}([[:space:]]+[^;&|<]*)?[[:space:]]*([;&|)]|\$)|(${stdin_w}([[:space:]][^;&|]*)?)?[[:space:]]*<<)"
interp() { # interp <name regex> <option regex> [wrappers]: the command up to its options
  printf '%s' "${start}${3-$wrap}${path}$1([[:space:]]+$2)*"
}
piped() { # piped <name regex> <option regex>: no program word or stdin, reads the pipe
  printf '%s' "\\|[[:space:]]*${wrap_cmd}${path}$1([[:space:]]+$2)*(${stdin_w}([[:space:]]+[^;&|<>]*)?)?[[:space:]]*([;&|)]|\$)"
}
py='python(3(\.[0-9]+)?)?'
{ has "$(interp "$py" "$opt_py")(${from_stdin}|[[:space:]]+-[A-Zabd-ln-z]*c)" "$b" ||
  has "$(interp node "$opt_node")(${from_stdin}|[[:space:]]+(-[ep]+|--eval|--print)(=|${e}))" "$b" ||
  has "$(interp ruby "$opt_ruby")(${from_stdin}|[[:space:]]+-[adlnpsvwW]*e${e})" "$b" ||
  has "$(interp perl "$opt_ruby")(${from_stdin}|[[:space:]]+-[adlnpstwCTW0]*[eE]${e})" "$b" ||
  has "$(interp '(bash|sh|zsh)' "$opt_sh")(${from_stdin}|[[:space:]]+-[A-Za-z]*s([[:space:]][^;&|]*)?<<)" "$b" ||
  has "$(piped "($py|node|ruby|perl)" "-$w*")" "$b" ||
  has "$(piped '(bash|sh|zsh)' "$opt_sh")" "$b"; } &&
  reject 'inline interpreter code (python3 -c, node -e/-p, ruby or perl -e, a program in a heredoc, a here-string, on stdin through -, /dev/stdin or a pipe) prompts the user. Write the script with the Write tool under /tmp/claude/<project>/<task>/ and run it by its path (python3 /tmp/claude/<project>/<task>/x.py), or use a project script under scripts/.'

# A shell with -c (also in a cluster: -ec, -xc) at command position hides the
# command it runs from every other rule. Not at command position it stays
# allowed (find -exec sh -c, | xargs sh -c), and so does a -c after the
# script path (bash script.sh -c x), which belongs to the script.
has "$(interp '(bash|sh|zsh)' "$opt_sh" "$wrap_cmd")[[:space:]]+-[A-Za-z]*c[A-Za-z]*(Q|[[:space:];&|)]|\$)" "$b" &&
  reject 'bash -c, sh -c or zsh -c prompts the user and hides the command from these rules. Run the command directly, or put it in a script under /tmp/claude/<project>/<task>/ and run it by its path.'

{ has '(^|[[:space:]=:<>])~(/|[[:space:]]|$)' "$b" || has '\$(HOME|\{HOME\})([^A-Za-z0-9_]|$)' "$x"; } &&
  reject 'paths under the home directory (~/, $HOME) prompt the user. Use project paths (temp files: /tmp/claude/<project>/); ask the tool for its own state (pnpm store path, go env GOCACHE).'

# A long command output is saved under the session's tool-results folder,
# which the sandbox cannot read: a shell read fails there and then prompts
# for a run outside the sandbox (an agent stalled on it).
has '/\.claude/projects/[^[:space:]]*/tool-results/' "$s" &&
  reject 'a saved command output (.claude/projects/.../tool-results/) cannot be read by a shell command: the sandbox denies it and a run outside it prompts the user. Use the Grep tool on that path, or the Read tool with offset and limit.'

# Any expansion outside single quotes, also inside double quotes: the path it
# yields is only known at run time, so it cannot be checked and prompts.
# $? and positional/special parameters ($1, $@, $$) are not matched.
has '\$[A-Za-z_{(]|`' "$x" &&
  reject 'variable or command expansion ($NAME, ${...}, $(...), backticks) prompts the user: the path is computed at run time and cannot be checked. Write literal paths; temp files go under the literal path /tmp/claude/<project>/, file content is created with the Write tool; a commit message is a plain -m "..." or -F /tmp/claude/<project>/<file>.'

[ "$compound" = 1 ] && has "${start}${wrap}(${excluded})([[:space:];&|)]|\$)" "$b" &&
  reject 'git, vouch and scripts/check run outside the sandbox only as a plain command (git <subcommand>, vouch ..., scripts/check) and prompt when chained or piped. Run each in its own call, without cd; use the command'"'"'s own options instead of a pipe (git log -n 5, not | head).'

# The allow rule is "scripts/check *": a path in front (an absolute path, a
# worktree's own copy, ./) is not matched by it and prompts the user.
# check-log, check-file and the other scripts are not matched.
has "${start}${wrap}[^[:space:];&|()]*/scripts/check([[:space:];&|)]|\$)" "$b" &&
  reject 'scripts/check with a path in front prompts the user. Type it as scripts/check with no path in front, from the main checkout; --dir <worktree> selects the tree it checks.'

# The stash is one list for all worktrees: an agent's pop takes the entry on
# top, which may be another agent's work. Reading the list
# stays allowed.
has "${start}${wrap}${path}git([[:space:]]+-C[[:space:]]+[^[:space:]]+)?[[:space:]]+stash([[:space:]]+(push|pop|apply|drop|clear|save|store|branch|create|-[^[:space:]]*))*[[:space:]]*(\$|[;&|)])" "$b" &&
  reject 'git stash is one list shared by all worktrees: a pop or drop can take another agent'"'"'s work. Keep unfinished work as a commit on your branch (git commit -m "WIP: ..."); the merge turn squashes it.'

# The git hooks are the merge gate; --no-verify is left to
# them: it skips only pre-commit, and the reference-transaction hook refuses a
# commit on main whose tree has not passed.
g="${start}${wrap}${path}git[[:space:]]([^;&|]*[[:space:]])?"
# -c core.hooksPath=… (or --config-env, or an include.path / includeIf that
# can carry one) and the GIT_CONFIG_COUNT/KEY_/PARAMETERS variables switch
# both git hooks off for that command; they are rejected anywhere in it.
raw="$(printf '%s' "$input" | jq -r '.tool_input.command // ""')"
{ grep -Eiq -- "(^|[^[:alnum:]_.-])git[[:space:]]([^;&|]*[[:space:]])?(-c[[:space:]]*|--config-env[=[:space:]])['\"]?(core\\.hookspath|include\\.path|includeif\\.|alias\\.)" <<<"$raw" ||
  grep -Eiq -- "(^|[^[:alnum:]_.-])git[[:space:]]([^;&|]*[[:space:]])?config[[:space:]][^;&|]*alias\\." <<<"$raw" ||
  grep -Eq -- 'GIT_CONFIG_(COUNT|KEY_|PARAMETERS)' <<<"$raw"; } &&
  reject 'git -c core.hooksPath=... (or include.path, includeIf, alias., git config alias., GIT_CONFIG_* variables) switches the gate'"'"'s git hooks off or hides the subcommand from these rules. Run git without it.'
# git sends the reference-transaction hook nothing for a copy onto main
# (branch -C/-c, --copy; git takes any unique abbreviation, --cop). A rename
# onto main is refused by the hook, but only after git has deleted the old
# branch in a transaction of its own. Both are rejected
# here; a target with quotes (Q in $b) or a backslash in it
# counts as main, since the shell may unquote it to main. A deletion of main
# is left to the hook.
has "${g}branch([[:space:]][^;&|]*)?[[:space:]](-[A-Za-z]*[CcMm][A-Za-z]*|--cop[a-z]*|--mo[a-z]*)([[:space:]][^;&|]*)?[[:space:]]([^[:space:];&|)]*(Q|\\\\)[^[:space:];&|)]*|(refs/heads/)?main)([[:space:];&|)]|\$)" "$b" &&
  reject 'a copy or rename onto main (or onto a quoted branch name) moves it past the gate or deletes the old branch. main moves only by git merge --ff-only <branch> or a commit on it; write a branch name unquoted.'

exit 0
