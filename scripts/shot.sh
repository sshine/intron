#!/usr/bin/env bash
# Record a VHS tape and extract the last coalesced frame to PNG.
# Run inside `nix develop` (vhs, ffmpeg and ImageMagick are pinned there).
set -euo pipefail

tape=${1:-screenshots/chat.tape}
out=${2:-/tmp/intron-capture}
[[ -f $tape ]] || {
	printf 'shot: no such tape: %s\n' "$tape" >&2
	exit 2
}
command -v vhs >/dev/null || {
	printf 'shot: vhs not found; run inside nix develop\n' >&2
	exit 2
}
if command -v magick >/dev/null; then
	convert=magick
elif command -v convert >/dev/null; then
	convert=convert
else
	printf 'shot: ImageMagick not found; run inside nix develop\n' >&2
	exit 2
fi

gif=$(awk '/^[[:space:]]*Output[[:space:]]+/ { print $2; exit }' "$tape")
[[ -n $gif ]] || {
	printf 'shot: tape has no Output line: %s\n' "$tape" >&2
	exit 2
}
name=$(basename "$tape" .tape)
mkdir -p "$out"
vhs "$tape"
"$convert" "$gif" -coalesce -delete 0--2 "$out/$name.png"
printf 'shot: wrote %s and %s\n' "$gif" "$out/$name.png"
