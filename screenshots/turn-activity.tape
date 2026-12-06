# Capture per-turn activity grouping: prose, a merged tool/thought summary,
# more prose, another summary.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/turn-activity.tape
#   magick screenshots/turn-activity.gif -coalesce -delete 0--2 /tmp/intron-capture/turn-activity-120x40.png
Output screenshots/turn-activity.gif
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

Type "./target/debug/intron --provider mock --log-level error --script screenshots/turn-activity.json"
Enter
Sleep 3s
Type "how many lines of code is intron?"
Sleep 4s
Ctrl+M
Sleep 1s
Ctrl+M
Sleep 6s
