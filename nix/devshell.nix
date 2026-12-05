{ inputs, ... }:
{
  imports = [ inputs.devshell.flakeModule ];
  perSystem =
    { config, pkgs, ... }:
    let
      rust-toolchain = pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;
    in
    {
      devshells.default = {
        packages = [
          rust-toolchain
          config.treefmt.build.wrapper
          config.hk-nix.package
          pkgs.cargo-watch
          pkgs.cargo-insta
          pkgs.deadnix
          pkgs.jq
          pkgs.stdenv.cc
          pkgs.just
          pkgs.vhs
          pkgs.tmux
          pkgs.ffmpeg
          pkgs.imagemagick
          pkgs.fontconfig
          pkgs.nerd-fonts.jetbrains-mono
        ];

        env = [
          { name = "RUST_BACKTRACE"; value = "1"; }
        ];

        devshell.motd = "";
        devshell.startup.hk.text = config.hk-nix.shellHook;
      };
    };
}
