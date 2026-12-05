# Capture the idle -> prompt -> reply flow at 120x40.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/chat.tape
# The GIF is for a demo; the PNG is the acceptance screenshot.
Output screenshots/chat-80x24.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 80
Set Rows 24
Set Padding 0
Set TypingSpeed 20ms
Set WaitTimeout 15s

Hide
Type "export XDG_CONFIG_HOME=$(mktemp -d) XDG_DATA_HOME=$(mktemp -d) XDG_STATE_HOME=$(mktemp -d) XDG_CACHE_HOME=$(mktemp -d)"
Enter
Type "clear"
Enter
Show
Sleep 300ms

Type "./target/debug/intron --provider mock --log-level error"
Enter
Wait+Screen /type a prompt/
Sleep 500ms
Type "hello from the tape"
Sleep 500ms
Enter
Wait+Screen /mock provider/
Sleep 500ms
Screenshot "screenshots/chat-120x40.png"
