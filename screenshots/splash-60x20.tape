# Capture the startup splash at 60x20.
# Run from the repository root after `cargo build -p intron`:
#   vhs screenshots/splash-60x20.tape
#   magick screenshots/splash-60x20.gif -coalesce -delete 0--2 /tmp/intron-capture/splash-60x20.png
Output screenshots/splash-60x20.gif
Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 16
Set LetterSpacing 0
Set Columns 60
Set Rows 20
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

Type "./target/debug/intron --provider mock --log-level error"
Enter
Sleep 15s
