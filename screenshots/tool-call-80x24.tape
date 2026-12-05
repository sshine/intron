# Capture a streamed tool call and its result at 120x40.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/tool-call.tape
#   magick screenshots/tool-call.gif -coalesce -delete 0--2 /tmp/intron-capture/tool-call-120x40.png
# VHS records a GIF; the PNG is extracted from its last coalesced frame.
Output screenshots/tool-call-80x24.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 80
Set Rows 24
Set Padding 0
Set TypingSpeed 20ms

Hide
Type "export XDG_CONFIG_HOME=$(mktemp -d) XDG_DATA_HOME=$(mktemp -d) XDG_STATE_HOME=$(mktemp -d) XDG_CACHE_HOME=$(mktemp -d)"
Enter
Type "bash scripts/tape-env.sh"
Enter
Type "clear"
Enter
Show
Sleep 1s

Type "./target/debug/intron --provider mock --log-level error --script screenshots/tool-call.json"
Enter
Sleep 3s
Type "read the readme"
Sleep 2s
Enter
Sleep 500ms
Enter
Sleep 5s
