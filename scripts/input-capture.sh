#!/usr/bin/env bash
# Drive intron's TUI through tmux and capture the input-control behavior.
#
# Covers: multi-line Shift+Enter, bracketed paste, history browsing (border
# tint), kill ring and clipboard, Up/Down line-boundary motion, PgUp while a
# run is still producing output, and the idle ^C quit modal.
#
# Run inside `nix develop`:  scripts/input-capture.sh [outdir]
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
out=${1:-/tmp/intron-input-capture}
mkdir -p "$out"
binary=$repo/target/debug/intron
[[ -x $binary ]] || (cd "$repo" && cargo build -p intron)

socket="intron-input-$$"
session=intron
root=$(mktemp -d "${TMPDIR:-/tmp}/intron-input.XXXXXX")
mkdir -p "$root"/{config,data,state,cache}

cleanup() {
	tmux -L "$socket" kill-server 2>/dev/null || true
	rm -rf "$root"
}
trap cleanup EXIT

cat >"$root/launch.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
export XDG_CONFIG_HOME="$root/config"
export XDG_DATA_HOME="$root/data"
export XDG_STATE_HOME="$root/state"
export XDG_CACHE_HOME="$root/cache"
export TERM=screen-256color
export COLORTERM=truecolor
cd "$repo"
args=(--provider mock --log-level error)
if [[ -n \${INTRON_SCRIPT:-} ]]; then
	args+=(--script "\$INTRON_SCRIPT")
fi
exec ./target/debug/intron "\${args[@]}"
EOF
chmod +x "$root/launch.sh"

cat >"$root/tmux.conf" <<'EOF'
set -g default-terminal "tmux-256color"
set -ga terminal-features ",*:RGB"
set -g status off
set -g mouse off
set -g set-clipboard on
set -g extended-keys on
EOF

start() {
	local size=$1 script=${2:-}
	tmux -L "$socket" kill-server 2>/dev/null || true
	rm -rf "$root"/{config,data,state,cache}
	mkdir -p "$root"/{config,data,state,cache}
	INTRON_SCRIPT="$script" tmux -L "$socket" -f "$root/tmux.conf" \
		new-session -d -s "$session" -x "${size%x*}" -y "${size#*x}" \
		-c "$repo" bash "$root/launch.sh"
	for _ in $(seq 1 225); do
		capture | grep -Fq 'mock/scripted' && return 0
		sleep 0.2
	done
	echo "input-capture: TUI never became ready" >&2
	capture >&2 || true
	return 1
}

capture() { tmux -L "$socket" capture-pane -p -t "$session"; }
capture_ansi() { tmux -L "$socket" capture-pane -e -p -t "$session"; }
send_lit() { tmux -L "$socket" send-keys -l -t "$session" "$1"; }
send_key() { tmux -L "$socket" send-keys -t "$session" "$1"; }
send_shift_enter() { send_lit $'\x1b[13;2u'; }
cursor() { tmux -L "$socket" display-message -p -t "$session" '#{cursor_x},#{cursor_y}'; }

wait_for() {
	local pattern=$1 deadline=$((SECONDS + ${2:-15}))
	while ((SECONDS < deadline)); do
		capture | grep -Fq -- "$pattern" && return 0
		sleep 0.15
	done
	echo "input-capture: timed out waiting for: $pattern" >&2
	capture >&2 || true
	return 1
}

# Wait for the run to stop owning the status row. Unlike `wait_for`, this works
# when the reply is deliberately below a paused viewport: the busy label lives
# on the status row, which is always visible.
wait_until_quiet() {
	local deadline=$((SECONDS + ${1:-20}))
	while ((SECONDS < deadline)); do
		if ! capture | grep -Eq 'thinking|running |calling |aborting'; then
			return 0
		fi
		sleep 0.15
	done
	echo "input-capture: timed out waiting for the run to finish" >&2
	capture >&2 || true
	return 1
}

assert_contains() {
	if ! capture | grep -Fq -- "$2"; then
		echo "input-capture: expected '$2' in $1" >&2
		capture >&2
		return 1
	fi
}

# --- 1. Multi-line Shift+Enter at both sizes ---------------------------------
for size in 120x40 80x24; do
	start "$size"
	send_lit 'first line'
	send_shift_enter
	send_lit 'second line'
	send_shift_enter
	send_lit 'third line'
	sleep 0.4
	capture >"$out/multiline-$size.txt"
	capture_ansi >"$out/multiline-$size.ansi"
	assert_contains "shift+enter ($size)" 'first line'
	assert_contains "shift+enter ($size)" 'second line'
	assert_contains "shift+enter ($size)" 'third line'
	if capture | grep -Fq 'mock provider (0)'; then
		echo "input-capture: Shift+Enter submitted the prompt" >&2
		exit 1
	fi
	send_key Enter
	wait_for 'mock provider (0)' 20
	capture >"$out/multiline-$size-submitted.txt"
done

# --- 2. Bracketed paste of several lines submits only on Enter ---------------
start 120x40
printf 'paste one\npaste two\npaste three' >"$root/paste.txt"
tmux -L "$socket" load-buffer -b intron-paste "$root/paste.txt"
tmux -L "$socket" paste-buffer -p -b intron-paste -t "$session"
sleep 0.5
capture >"$out/paste-120x40.txt"
assert_contains 'bracketed paste' 'paste one'
assert_contains 'bracketed paste' 'paste three'
if capture | grep -Fq 'mock provider (0)'; then
	echo "input-capture: bracketed paste submitted early" >&2
	exit 1
fi
send_key Enter
wait_for 'mock provider (0)' 20
capture >"$out/paste-120x40-submitted.txt"

# --- 3. History browsing: border tint, draft detach, draft restore -----------
start 120x40
send_lit 'older command'
send_key Enter
wait_for 'mock provider (0)' 20
send_lit 'newer command'
send_key Enter
wait_for 'mock provider (1)' 20
send_lit 'current draft'
# The first Up walks to the start of the single visual line; the second
# recalls the newest history entry.
send_key Up
send_key Up
sleep 0.4
capture >"$out/history-up-120x40.txt"
capture_ansi >"$out/history-up-120x40.ansi"
assert_contains 'history launch' 'newer command'
if ! grep -Fq '125;89;65' "$out/history-up-120x40.ansi"; then
	echo "input-capture: history border was not darkened" >&2
	exit 1
fi
send_key Down
sleep 0.4
capture >"$out/history-down-120x40.txt"
assert_contains 'draft restore' 'current draft'
# The controller keeps the browse position on the unsent draft, so one Up
# returns to the newest sent entry instead of re-stashing the draft.
send_key Up
sleep 0.4
capture >"$out/history-up-from-draft-120x40.txt"
assert_contains 'up from draft' 'newer command'
# Editing a recalled item makes an unsent copy: the border returns to the
# normal tint even though the text came from history.
send_lit ' edited'
sleep 0.4
capture >"$out/history-detach-120x40.txt"
capture_ansi >"$out/history-detach-120x40.ansi"
assert_contains 'history detach' 'newer command edited'
if grep -Fq '125;89;65' "$out/history-detach-120x40.ansi"; then
	echo "input-capture: the detach kept the history tint" >&2
	exit 1
fi
# Up walks back to the composer draft, Up again to the sent entry, and Down
# returns through the draft.
send_key Up
sleep 0.3
capture >"$out/history-edit-up-draft-120x40.txt"
assert_contains 'up to the draft' 'current draft'
send_key Up
sleep 0.3
capture >"$out/history-edit-up-sent-120x40.txt"
assert_contains 'up to the sent entry' 'newer command'
send_key Down
sleep 0.3
capture >"$out/history-edit-down-draft-120x40.txt"
assert_contains 'down through the draft' 'current draft'

# --- 3b. The exact draft sequence at 80x24 --------------------------------
start 80x24
send_lit 'first'
send_key Enter
wait_for 'mock provider (0)' 20
send_lit 'new'
# The first Up moves to the visual start; the second recalls "first".
send_key Up
send_key Up
sleep 0.3
capture >"$out/history-draft-80x24.txt"
capture_ansi >"$out/history-draft-80x24.ansi"
assert_contains 'history recall (80x24)' 'first'
if ! grep -Fq '125;89;65' "$out/history-draft-80x24.ansi"; then
	echo "input-capture: sent history entry was not darkened at 80x24" >&2
	exit 1
fi
# Down restores the unsent draft and its normal primary border.
send_key Down
sleep 0.3
capture >"$out/history-restored-80x24.txt"
capture_ansi >"$out/history-restored-80x24.ansi"
assert_contains 'draft restore (80x24)' 'new'
if grep -Fq '125;89;65' "$out/history-restored-80x24.ansi"; then
	echo "input-capture: the unsent draft kept the history tint at 80x24" >&2
	exit 1
fi
# Edit a recalled entry into an unsent copy, then walk the stack.
send_key Up
send_lit ' edited'
sleep 0.3
capture >"$out/history-edit-80x24.txt"
assert_contains 'unsent copy (80x24)' 'first edited'
send_key Up
sleep 0.3
capture >"$out/history-edit-up-draft-80x24.txt"
assert_contains 'up to the draft (80x24)' 'new'
send_key Up
sleep 0.3
capture >"$out/history-edit-up-sent-80x24.txt"
assert_contains 'up to sent history (80x24)' 'first'
send_key Down
sleep 0.3
capture >"$out/history-edit-down-draft-80x24.txt"
assert_contains 'down through the draft (80x24)' 'new'

# --- 4. Kill ring and system clipboard ---------------------------------------
start 120x40
send_lit 'keep this text'
send_key C-u
sleep 1
capture >"$out/kill-120x40.txt"
clipboard_reader=""
for candidate in "wl-paste --no-newline" "xclip -selection clipboard -o" "pbpaste"; do
	read -r -a parts <<<"$candidate"
	if command -v "${parts[0]}" >/dev/null 2>&1; then
		clipboard_reader=$candidate
		break
	fi
done
if [[ -n $clipboard_reader ]]; then
	clipboard=$($clipboard_reader 2>/dev/null || true)
	printf '%s' "$clipboard" >"$out/clipboard-120x40.txt"
	if [[ $clipboard != 'keep this text' ]]; then
		echo "input-capture: system clipboard did not receive ^U (got: ${clipboard:-<empty>})" >&2
		exit 1
	fi
else
	printf 'no wl-paste, xclip or pbpaste on PATH; system clipboard not asserted\n' \
		>"$out/clipboard-120x40.txt"
fi
send_key C-y
sleep 0.8
capture >"$out/yank-120x40.txt"
assert_contains 'kill ring yank' 'keep this text'
# ^Y inserts at the cursor, not at the end.
send_key C-u
send_lit 'world'
send_key Home
send_key Right
send_key C-u
send_lit 'hand'
send_key Home
send_key Right
send_key C-y
sleep 0.8
capture >"$out/yank-at-cursor-120x40.txt"
assert_contains 'yank at cursor' 'hworldand'
# ^K kills to end, ^W deletes a word backward.
send_key C-u
send_lit 'alpha beta gamma'
send_key Home
send_key C-k
sleep 0.3
if capture | grep -Fq 'alpha beta gamma'; then
	echo "input-capture: ^K did not kill to the end" >&2
	exit 1
fi
send_lit 'one two'
send_key C-w
sleep 0.3
capture >"$out/word-kill-120x40.txt"
assert_contains '^W' 'one'

# --- 5. Up/Down line-boundary motion ----------------------------------------
start 120x40
send_lit 'abc'
send_shift_enter
send_lit 'def'
sleep 0.3
# End of the bottom line: Up lands on the top line at the same column, then a
# second Up moves to the start of that line.
send_key Up
sleep 0.25
up_once=$(cursor)
send_key Up
sleep 0.25
up_twice=$(cursor)
# Down on the top line moves to the bottom line, then Down on the last visual
# line moves to its end.
send_key Down
sleep 0.25
down_once=$(cursor)
send_key Down
sleep 0.25
down_twice=$(cursor)
printf 'up_once=%s up_twice=%s down_once=%s down_twice=%s\n' \
	"$up_once" "$up_twice" "$down_once" "$down_twice" >"$out/boundary-120x40.txt"
capture >>"$out/boundary-120x40.txt"
# The composer text starts at x=2 (border + padding).
if [[ ${up_twice%,*} -ne 2 ]]; then
	echo "input-capture: Up did not stop at the start of the top line: $up_twice" >&2
	exit 1
fi
if [[ ${down_twice%,*} -ne 5 ]]; then
	echo "input-capture: Down did not reach the end of the bottom line: $down_twice" >&2
	exit 1
fi
# A long wrapped line at 80 columns: six visual lines must not recall history.
start 80x24
send_lit "$(printf 'word %.0s' {1..30})"
sleep 0.3
for _ in $(seq 1 6); do send_key Up; done
sleep 0.3
cursor >"$out/boundary-wrapped-80x24.txt"
capture >>"$out/boundary-wrapped-80x24.txt"

# --- 6. PgUp while the run still produces output -----------------------------
cat >"$root/stream.json" <<'EOF'
{"turns":[
  {"text":"prefill done","tool_calls":[{"name":"bash","arguments":{"command":"seq 1 80"}}],"stop":"tool_calls"},
  {"text":"prefill complete. This first reply is deliberately long so the transcript overflows the viewport before the slow run starts. It keeps going with ordinary prose about reading older output, paging through a run while it is still active, and expecting the viewport to stay where the reader left it. Without that overflow a page-up could not pause follow mode, so this paragraph supplies enough wrapped lines to make the following capture meaningful. It continues for several more sentences in the same calm voice, adding no new information but plenty of rows, and then it stops. A second paragraph does the same thing again: it describes looking back through a long tool call, watching rows appear below the fold, and wanting the screen to remain still while the agent is still busy. It keeps the wording plain and repeats itself on purpose, because the point is the row count rather than the prose. A third paragraph follows with the same cadence and the same subject, adding still more wrapped lines above the input so that a page-up has room to move and follow mode has something to pause. It mentions the scrollbar, the status rows, and the composer without asking the reader to remember any of it. The fourth and final paragraph closes the prefill by restating the setup one last time: the transcript is now taller than the viewport, the run is about to start, and the next capture will press page-up while output is still arriving."},
  {"text":"slow start","tool_calls":[{"name":"bash","arguments":{"command":"seq 100 300; sleep 5"}}],"stop":"tool_calls"},
  {"text":"The final answer streams many words so the transcript keeps growing while the user is reading older lines. The viewport must stay anchored where PgUp left it instead of jumping back to the bottom on every delta. This paragraph continues for a while to make that growth visible and unambiguous on screen for the capture. It also proves that explicit scrolling wins over automatic following."}
]}
EOF
start 120x40 "$root/stream.json"
send_lit 'prefill'
send_key Enter
wait_for 'prefill complete' 20
send_lit 'slow run'
send_key Enter
wait_for 'slow start' 15
# Content already overflows from the prefill turn, so PgUp pauses follow.
for _ in $(seq 1 5); do send_key PPage; done
sleep 0.4
transcript_before=$(capture | head -n 34)
printf '%s\n' "$transcript_before" >"$out/pgup-before-120x40.txt"
capture >"$out/pgup-before-full-120x40.txt"
wait_until_quiet 30
transcript_after=$(capture | head -n 34)
printf '%s\n' "$transcript_after" >"$out/pgup-after-120x40.txt"
capture >"$out/pgup-after-full-120x40.txt"
# The viewport may reflow by a row when the scrollbar appears, but it must not
# jump to the bottom: the final answer stays below the paused viewport while
# the early transcript is still visible.
if grep -Fq 'The final answer streams' "$out/pgup-after-120x40.txt"; then
	echo "input-capture: the transcript jumped to the bottom while follow was paused" >&2
	diff -u "$out/pgup-before-120x40.txt" "$out/pgup-after-120x40.txt" >&2 || true
	exit 1
fi
assert_file_contains() {
	local file=$1 text=$2
	if ! grep -Fq -- "$text" "$file"; then
		echo "input-capture: expected '$text' in $file" >&2
		cat "$file" >&2
		return 1
	fi
}
assert_file_contains "$out/pgup-after-120x40.txt" 'prefill complete'
assert_file_contains "$out/pgup-after-120x40.txt" 'slow start'
# PgDn returns to the bottom and resumes following.
send_key NPage
send_key NPage
send_key NPage
send_key NPage
send_key NPage
sleep 0.4
capture >"$out/pgup-resumed-120x40.txt"
assert_file_contains "$out/pgup-resumed-120x40.txt" 'The final answer streams'

# --- 7. ^X is unbound; ^C aborts a busy run without showing the modal ------
cat >"$root/abort.json" <<'EOF'
{"turns":[
  {"text":"slow start","tool_calls":[{"name":"bash","arguments":{"command":"seq 1 20; sleep 5"}}],"stop":"tool_calls"},
  {"text":"should not finish"}
]}
EOF
start 120x40 "$root/abort.json"
send_lit 'slow run'
send_key Enter
wait_for 'slow start' 15
send_key C-x
sleep 0.3
if ! tmux -L "$socket" has-session -t "$session" 2>/dev/null; then
	echo "input-capture: ^X quit the TUI" >&2
	exit 1
fi
if capture | grep -Fq 'Do you want to quit?'; then
	echo "input-capture: ^X opened the quit modal" >&2
	exit 1
fi
send_key C-c
sleep 0.5
capture >"$out/busy-abort-120x40.txt"
if capture | grep -Fq 'Do you want to quit?'; then
	echo "input-capture: ^C showed the modal while the agent was busy" >&2
	exit 1
fi
wait_until_quiet 20
capture >"$out/busy-abort-done-120x40.txt"
send_lit 'still here'
sleep 0.3
capture >"$out/busy-abort-composer-120x40.txt"
assert_contains 'composer after abort' 'still here'

# --- 8. Idle ^C quit modal, second ^C exits --------------------------------
start 120x40
send_key C-c
sleep 0.5
capture >"$out/quit-modal-120x40.txt"
capture_ansi >"$out/quit-modal-120x40.ansi"
assert_contains 'quit modal' 'Do you want to quit?'
assert_contains 'quit modal' 'Confirm by pressing ^C again.'
send_lit 'x'
sleep 0.3
capture >"$out/quit-modal-dismissed-120x40.txt"
if capture | grep -Fq 'Do you want to quit?'; then
	echo "input-capture: a normal key did not dismiss the modal" >&2
	exit 1
fi
send_key C-c
sleep 0.4
send_key C-c
for _ in $(seq 1 15); do
	tmux -L "$socket" has-session -t "$session" 2>/dev/null || break
	sleep 0.2
done
if tmux -L "$socket" has-session -t "$session" 2>/dev/null; then
	echo "input-capture: the second ^C did not exit" >&2
	exit 1
fi

# --- 9. 60x20 spacing -------------------------------------------------------
start 60x20
capture >"$out/spacing-60x20.txt"
capture_ansi >"$out/spacing-60x20.ansi"

echo "input-capture: wrote captures to $out"
