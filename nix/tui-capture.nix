# Project-local TUI capture tools.
#
# Imported by nix/devshell.nix. It merges the capture tools and a fontconfig
# file into devshells.default, so VHS can resolve the Nerd Font and `just shot`
# works without any ad-hoc installation.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      font = pkgs.nerd-fonts.jetbrains-mono;
      fontsConf = pkgs.makeFontsConf {
        fontDirectories = [ font ];
      };
    in
    {
      devshells.default = {
        packages = [
          pkgs.vhs
          pkgs.tmux
          pkgs.ffmpeg
          pkgs.imagemagick
          pkgs.fontconfig
          font
        ];

        env = [
          {
            name = "FONTCONFIG_FILE";
            value = "${fontsConf}";
          }
          {
            name = "TUI_CAPTURE_FONT";
            value = "JetBrainsMono Nerd Font Mono";
          }
          {
            name = "TUI_CAPTURE_COLUMNS";
            value = "120";
          }
          {
            name = "TUI_CAPTURE_ROWS";
            value = "40";
          }
        ];
      };
    };
}
