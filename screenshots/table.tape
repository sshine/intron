# Capture assistant prose tables at 120x40: rounded borders, right-aligned
# numeric columns, and two tables in one reply.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/table.tape
#   magick screenshots/table.gif -coalesce -delete 0--2 /tmp/intron-capture/table-120x40.png
# VHS records a GIF; the PNG is extracted from its last coalesced frame.
Output screenshots/table.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 120
Set Rows 40
Set Padding 0
Set TypingSpeed 50ms

Hide
Type "export XDG_CONFIG_HOME=$(mktemp -d) XDG_DATA_HOME=$(mktemp -d) XDG_STATE_HOME=$(mktemp -d) XDG_CACHE_HOME=$(mktemp -d)"
Enter
Type "bash scripts/tape-env.sh"
Enter
Type "clear"
Enter
Show
Sleep 1s

Type "./target/debug/intron --provider mock --log-level error --script screenshots/table.json"
Enter
Sleep 3s
Type "show the lines of code report"
Sleep 4s
Ctrl+M
Sleep 1s
Ctrl+M
Sleep 6s
