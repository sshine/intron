#!/usr/bin/env bash
# Capture intron's TUI through tmux with the deterministic mock provider.
# The skill's approach: private socket, fixed pane, isolated XDG dirs, poll for
# state, save text and ANSI, and assert the status rows.
set -euo pipefail

usage() {
	cat <<'EOF'
tmux-capture.sh — capture intron's TUI text screen.

Usage:
  scripts/tmux-capture.sh [options]

Options:
  -z, --size COLSxROWS   pane size (default: 120x40)
  -o, --out DIR          output directory (default: /tmp/intron-capture)
  -p, --prompt TEXT      prompt to submit (default: hello from tmux)
      --keep             keep the tmux server and temporary XDG root
  -h, --help             show this help

Requires tmux. Run it inside `nix develop`, or with tmux on PATH.
EOF
}

die() {
	printf 'tmux-capture: %s\n' "$*" >&2
	exit 1
}

size=120x40
out=/tmp/intron-capture
prompt="hello from tmux"
keep=0

while (($#)); do
	case $1 in
	-h | --help)
		usage
		exit 0
		;;
	-z | --size)
		size=${2:?--size needs a value}
		shift 2
		;;
	-o | --out)
		out=${2:?--out needs a value}
		shift 2
		;;
	-p | --prompt)
		prompt=${2:?--prompt needs a value}
		shift 2
		;;
	--keep)
		keep=1
		shift
		;;
	*) die "unknown option: $1" ;;
	esac
done

[[ $size =~ ^([0-9]+)x([0-9]+)$ ]] || die "size must be COLSxROWS, got: $size"
cols=${BASH_REMATCH[1]}
rows=${BASH_REMATCH[2]}
command -v tmux >/dev/null || die "tmux not found; run inside nix develop"

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
binary=$repo_root/target/debug/intron
if [[ ! -x $binary ]]; then
	(cd "$repo_root" && cargo build -p intron)
fi

root=$(mktemp -d "${TMPDIR:-/tmp}/intron-tmux.XXXXXX")
socket="intron-capture-$$"
session=intron
mkdir -p "$root"/{config,data,state,cache} "$out"

cleanup() {
	if ((keep)); then
		printf 'tmux-capture: kept %s (socket %s, session %s)\n' "$root" "$socket" "$session" >&2
	else
		tmux -L "$socket" kill-server 2>/dev/null || true
		rm -rf "$root"
	fi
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

tmux -L "$socket" -f "$root/tmux.conf" \
	new-session -d -s "$session" -x "$cols" -y "$rows" -c "$repo_root" \
	bash "$root/launch.sh"

capture() {
	tmux -L "$socket" capture-pane -p -t "$session"
}

wait_for() {
	local pattern=$1 deadline=$((SECONDS + ${2:-15}))
	while ((SECONDS < deadline)); do
		if capture | grep -Eq -- "$pattern"; then
			return 0
		fi
		sleep 0.2
	done
	printf 'tmux-capture: timed out waiting for %s\n' "$pattern" >&2
	capture >&2 || true
	return 1
}

wait_for 'mock/scripted' 45 || die "the TUI never reached the idle state"
tmux -L "$socket" send-keys -l -t "$session" "$prompt"
tmux -L "$socket" send-keys -t "$session" Enter
wait_for 'mock provider \(0\)' 20 || die "the mock reply never completed"

text="$out/intron-$size.txt"
ansi="$out/intron-$size.ansi"
capture >"$text"
tmux -L "$socket" capture-pane -e -p -t "$session" >"$ansi"

grep -Fq 'intron · type a prompt' "$text" || die "banner missing; see $text"
grep -Fq 'mock provider (0)' "$text" || die "reply missing; see $text"
if grep -Fq 'done after' "$text"; then
	die "the old done-after-turn status widget is still visible; see $text"
fi
grep -Fq 'mock/scripted' "$text" || die "model status missing; see $text"

printf 'tmux-capture: wrote %s and %s\n' "$text" "$ansi"
