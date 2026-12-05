# Capture the idle -> prompt -> reply flow at 120x40.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/chat.tape
#   magick screenshots/chat.gif -coalesce -delete 0--2 /tmp/intron-capture/chat-120x40.png
# VHS records a GIF; the PNG is extracted from its last coalesced frame.
Output screenshots/chat-60x20.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 60
Set Rows 20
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

Type "./target/debug/intron --provider mock --log-level error"
Enter
Sleep 3s
Type "hello from the tape"
Sleep 2s
Enter
Sleep 500ms
Enter
Sleep 4s
