# Capture the idle -> prompt -> reply flow at 80x24.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/chat-80x24.tape
#   magick screenshots/chat-80x24.gif -coalesce -delete 0--2 /tmp/intron-capture/chat-80x24.png
# VHS records a GIF; the PNG is extracted from its last coalesced frame.
Output screenshots/chat-80x24.gif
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
Type "clear"
Enter
Show
Sleep 1s

Type "./target/debug/intron --provider mock --log-level error"
Enter
Sleep 3s
Type "hello from the tape"
Sleep 1s
Enter
Sleep 4s
