#!/usr/bin/env bash
# Drive the TUI with tmux and assert the `!` shell line: its border colour,
# its transcript block, its exit status, and that the model is never prompted.
set -euo pipefail

repo_root=/home/sshine/Projects/nursery/intron/intron-rs
root=$(mktemp -d "${TMPDIR:-/tmp}/intron-shell.XXXXXX")
socket="intron-shell-$$"
session=intron
out=/tmp/intron-shell
mkdir -p "$root"/{config,data,state,cache} "$out"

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
cd "$repo_root"
clear
exec ./target/debug/intron --provider mock --log-level error
EOF
chmod +x "$root/launch.sh"

cat >"$root/tmux.conf" <<'EOF'
set -g default-terminal "tmux-256color"
set -ga terminal-features ",*:RGB"
set -g status off
set -g mouse off
EOF

tmux -L "$socket" -f "$root/tmux.conf" new-session -d -s "$session" \
	-x 120 -y 40 -c "$repo_root" bash "$root/launch.sh"

capture() { tmux -L "$socket" capture-pane -p -t "$session"; }
capture_ansi() { tmux -L "$socket" capture-pane -e -p -t "$session"; }

die() {
	echo "shell-check: $*" >&2
	exit 1
}

wait_for() {
	local pattern=$1 deadline=$((SECONDS + ${2:-15}))
	while ((SECONDS < deadline)); do
		capture | grep -Eq -- "$pattern" && return 0
		sleep 0.2
	done
	echo "timed out waiting for $pattern" >&2
	capture >&2
	return 1
}

wait_for 'mock/scripted' 45

# The border beside the composer says where the line will go. A `!` line is
# the accent colour (157;124;216), not the prompt colour (250;178;131).
tmux -L "$socket" send-keys -l -t "$session" '!printf shell-hello'
sleep 0.6
capture_ansi >"$out/shell-border.ansi"
capture >"$out/shell-border.txt"
grep -Fq '38;2;157;124;216m┃' "$out/shell-border.ansi" ||
	die "the shell line did not colour the composer border"
grep -Fq '38;2;250;178;131m┃' "$out/shell-border.ansi" &&
	die "the shell line kept the prompt border colour"

# Clear the composer back to a prompt, then run the line for real.
tmux -L "$socket" send-keys -t "$session" C-u
tmux -L "$socket" send-keys -l -t "$session" '!printf shell-hello'
sleep 0.3
tmux -L "$socket" send-keys -t "$session" Enter
wait_for 'shell-hello' 20

tmux -L "$socket" send-keys -l -t "$session" '!exit 7'
tmux -L "$socket" send-keys -t "$session" Enter
wait_for 'exit status 7' 20

# The model must not have been prompted: no mock reply is in the transcript.
if capture | grep -Fq 'mock provider (0)'; then
	echo "a shell line reached the model" >&2
	capture >&2
	exit 1
fi

capture >"$out/final.txt"
echo "ok: wrote $out/final.txt and $out/shell-border.ansi"
