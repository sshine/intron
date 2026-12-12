{ inputs, ... }:
{
  imports = [
    inputs.devshell.flakeModule
    ./tui-capture.nix
  ];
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
        ];

        env = [
          {
            name = "RUST_BACKTRACE";
            value = "1";
          }
          # rustc adds `-liconv` to every Darwin link, but the nixpkgs
          # apple-sdk ships no libiconv stub. Point the compiler's link
          # search path at the package so the flag resolves.
          {
            name = "LIBRARY_PATH";
            value = "${pkgs.libiconv}/lib";
          }
        ];

        devshell.motd = "";
        devshell.startup.hk.text = config.hk-nix.shellHook;
      };
    };
}
