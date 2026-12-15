#!/bin/sh
# Fake Claude Code for the chat tests. Per process: args-<n>.txt (one
# argument per line), key-<n>.txt and env-<n>.txt (its PONS_* variables); per message: prompt-<m>.txt. With
# `--input-format stream-json` it reads stream-json user messages until end
# of input: each is echoed back (replayed) when taken in, a message arriving
# mid-turn joins the turn at its next step, an `interrupt` control request
# ends the turn (queued messages then run). Otherwise it reads one prompt
# from stdin. Live stdin lines are kept in stdin-<n>.jsonl; with
# $FAKE_OUT/stall present, the next line read makes it stop reading (stuck).
# A prompt with SLOW runs a slow tool mid-turn ($FAKE_SLOW_SECS, else 30s)
# and its later steps take a moment ($FAKE_STEP_SECS, else 1s), as model
# calls and tools do. Like Claude Code, input that arrives mid-turn is taken
# in after a tool result, before the next model call.
# Live, a prompt with BGTASK starts a background task (a `sleep` in the
# process group, its pid in bgtask.pid) and reports it like Claude Code's
# background Bash; BGDONE finishes it. A `stop_task` control request stops
# it and reports it stopped, like Claude Code 2.1.337 does (task_updated
# killed, task_notification stopped, then success), or
# (with $FAKE_OUT/refuse-stop present) is refused with an error response.
n=0
while ! mkdir "$FAKE_OUT/claim-args-$n" 2>/dev/null; do n=$((n+1)); done
for a; do echo "$a"; done > "$FAKE_OUT/args-$n.tmp"
echo "${ANTHROPIC_API_KEY:-unset}" > "$FAKE_OUT/key-$n.txt"
env | grep "^PONS_" > "$FAKE_OUT/env-$n.txt"
mv "$FAKE_OUT/args-$n.tmp" "$FAKE_OUT/args-$n.txt"
session=""; prev=""; live=""
for a; do
  case "$prev" in --session-id|--resume) session="$a";; esac
  if [ "$prev" = "--input-format" ] && [ "$a" = "stream-json" ]; then live=1; fi
  prev="$a"
done
record() {
  m=0
  while ! mkdir "$FAKE_OUT/claim-prompt-$m" 2>/dev/null; do m=$((m+1)); done
  printf '%s' "$1" > "$FAKE_OUT/prompt-$m.tmp"
  mv "$FAKE_OUT/prompt-$m.tmp" "$FAKE_OUT/prompt-$m.txt"
}
init() {
  echo '{"type":"system","subtype":"init","cwd":"'"$PWD"'","session_id":"'"$session"'","model":"claude-fake","permissionMode":"default"}'
}
slow() {
  case "$1" in *SLOW*)
    echo '{"type":"assistant","message":{"content":[{"type":"text","text":"thinking slowly"},{"type":"tool_use","id":"toolu_slow","name":"Bash","input":{"command":"sleep"}}]},"parent_tool_use_id":null}'
    sleep "${FAKE_SLOW_SECS:-30}"
    # A deterministic completion gate for handoff tests (no timing race).
    while [ -e "$FAKE_OUT/hold-turn" ]; do sleep 0.05; done
    echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_slow","content":"slept"}]},"parent_tool_use_id":null}'
    step=1;;
  esac
}
# A model call or tool taking a moment (slow turns only).
pause() { if [ -n "$step" ]; then sleep "${FAKE_STEP_SECS:-1}"; fi; }
bg_event() {
  echo '{"type":"system","subtype":"'"$1"'","task_id":"bgtask1","run_id":"run1","tool_use_id":"toolu_bg"'"$2"',"uuid":"bg-'"$1"'","session_id":"'"$session"'"}'
}
bg_tasks() {
  echo '{"type":"system","subtype":"background_tasks_changed","tasks":['"$1"'],"uuid":"bg-changed","session_id":"'"$session"'"}'
}
background() {
  case "$1" in *BGTASK*)
    ( sleep 600 >/dev/null 2>&1 & echo $! > "$FAKE_OUT/bgtask.pid" )
    bg_event task_started ',"description":"Start Metro from the main checkout","is_backgrounded":true,"task_type":"local_bash"'
    bg_tasks '{"task_id":"bgtask1","run_id":"run1","task_type":"local_bash","description":"Start Metro from the main checkout"}';;
  esac
  case "$1" in *BGDONE*)
    kill "$(cat "$FAKE_OUT/bgtask.pid")" 2>/dev/null
    bg_event task_notification ',"status":"completed","output_file":"","summary":"Start Metro from the main checkout"'
    bg_event task_updated ',"patch":{"status":"completed","end_time":1}'
    bg_tasks '';;
  esac
}
tools() {
  pause
  echo '{"type":"assistant","message":{"content":[{"type":"text","text":"on it"},{"type":"tool_use","id":"toolu_1","name":"mcp__pons__pons_lanes","input":{}}]},"parent_tool_use_id":null}'
  pause
  echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"[]"}]},"parent_tool_use_id":null}'
  if [ -n "$live" ]; then join; fi
  echo '{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]},"parent_tool_use_id":null}'
}
result() {
  echo '{"type":"result","subtype":"'"$1"'","is_error":false,"duration_ms":10,"num_turns":2,"result":"done","session_id":"'"$session"'","total_cost_usd":'"$2"',"usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
}
if [ -z "$live" ]; then
  prompt=$(cat); record "$prompt"; init; slow "$prompt"; tools; result success 0.01
  exit 0
fi

# Live: a turn runs in the background so input keeps being read. The lock
# keeps "is a turn running / what's pending" consistent between the two.
q="$FAKE_OUT/pending-$n"
busy="$FAKE_OUT/busy-$n"
lk="$FAKE_OUT/lock-$n"
count="$FAKE_OUT/turns-$n"
echo 0 > "$count"
tab=$(printf '\t')
lock() { while ! mkdir "$lk" 2>/dev/null; do sleep 0.05; done; }
unlock() { rmdir "$lk"; }
cost() { k=$(( $(cat "$count") + 1 )); echo $k > "$count"; printf '0.%02d' "$k"; }
# Replay and record each message in file $1; their text goes to $1.text.
take_in() {
  : > "$1.text"
  while IFS="$tab" read -r u c; do
    echo '{"type":"user","message":{"role":"user","content":"(replayed)"},"session_id":"'"$session"'","parent_tool_use_id":null,"uuid":"'"$u"'","isReplay":true}'
    record "$c"
    printf '%s\n' "$c" >> "$1.text"
  done < "$1"
}
# Messages that came in meanwhile join this turn at its next step.
join() {
  lock; joined=""; if [ -s "$q" ]; then mv "$q" "$batch.join"; joined=1; fi; unlock
  if [ -n "$joined" ]; then take_in "$batch.join"; fi
}
turn() {
  batch="$1"
  while :; do
    step=""
    init
    take_in "$batch"
    slow "$(cat "$batch.text")"
    background "$(cat "$batch.text")"
    join
    tools
    result success "$(cost)"
    # Anything later is the next turn.
    lock
    if [ -s "$q" ]; then mv "$q" "$batch"; unlock; else rm -f "$busy"; unlock; return; fi
  done
}
start() { touch "$busy"; mv "$q" "$q.b"; turn "$q.b" 2>/dev/null & job=$!; }
job=""
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_OUT/stdin-$n.jsonl"
  # A stuck process: stops reading its input (once per $FAKE_OUT/stall).
  if [ -e "$FAKE_OUT/stall" ]; then rm -f "$FAKE_OUT/stall"; sleep 600; fi
  case "$line" in
    *'"subtype":"stop_task"'*)
      rid=$(printf '%s\n' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      if [ -e "$FAKE_OUT/refuse-stop" ]; then
        echo '{"type":"control_response","response":{"subtype":"error","request_id":"'"$rid"'","error":"stop_task is not supported in this context"}}'
      else
        kill "$(cat "$FAKE_OUT/bgtask.pid")" 2>/dev/null
        bg_event task_updated ',"patch":{"status":"killed","end_time":1}'
        bg_event task_notification ',"status":"stopped","output_file":"","summary":"Background command \"Start Metro from the main checkout\" was stopped"'
        bg_tasks ''
        echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$rid"'","response":{}}}'
      fi
      ;;
    *'"control_request"'*)
      rid=$(printf '%s\n' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$rid"'"}}'
      lock
      if [ -e "$busy" ]; then
        pkill -P "$job" 2>/dev/null; kill "$job" 2>/dev/null; wait "$job" 2>/dev/null
        rm -f "$busy"
        echo '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]},"parent_tool_use_id":null}'
        result error_during_execution "$(cost)"
        if [ -s "$q" ]; then start; fi
      fi
      unlock
      ;;
    *'"type":"user"'*)
      u=$(printf '%s\n' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')
      c=$(printf '%s\n' "$line" | sed 's/.*"content":"\(.*\)"}}$/\1/')
      lock
      printf '%s\t%s\n' "$u" "$c" >> "$q"
      [ -e "$busy" ] || start
      unlock
      ;;
  esac
done
wait
