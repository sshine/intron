# Capture an error turn at 120x40.
# Run from the repository root after `cargo build -p intron`.
Output screenshots/error.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 120
Set Rows 40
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
Sleep 300ms
Type "./target/debug/intron --provider mock --log-level error --script screenshots/error.json"
Enter
Sleep 3s
Type "please fail"
Sleep 500ms
Enter
Sleep 500ms
Enter
Sleep 4s
