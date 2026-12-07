#!/bin/bash
# PermissionRequest hook: every permission prompt is denied at once, for the
# main session and every subagent alike, so an autonomous run never waits for
# a user who is not there. The denied call's message tells Claude to report
# the exact command instead of trying another form of it.
# Each request is noted in one line of the log below, as evidence.
log="/tmp/claude/${CLAUDE_PROJECT_DIR##*/}/permission-requests.log"

input="$(cat)"

mkdir -p "${log%/*}" 2>/dev/null
printf '%s' "$input" | jq -c --arg t "$(date '+%Y-%m-%d %H:%M:%S')" \
  '{time: $t, decision: "deny", agent: (.agent_type // "main"), tool: .tool_name, input: (.tool_input | tostring | .[0:300])}' \
  >>"$log" 2>/dev/null

printf '%s' '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"Permission prompts are auto-rejected in this project: this call is refused. Do not try another form of it. Finish what is unaffected, then report the exact command and what you need."}}}'
exit 0
