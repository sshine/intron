{ ... }:
{
  perSystem =
    { pkgs, lib, ... }:
    rec {
      packages.default = pkgs.rustPlatform.buildRustPackage {
        pname = "intron";
        version = "0.1.0";
        src = ../.;
        cargoLock = {
          lockFile = ../Cargo.lock;
          allowBuiltinFetchGit = true;
        };
        buildNoDefaultFeatures = true;
        meta = {
          description = "A scriptable coding harness in Rust and Scheme";
          mainProgram = "intron";
          license = lib.licenses.mit;
        };
      };

      checks.intron = packages.default;

      apps.default = {
        type = "app";
        program = lib.getExe packages.default;
      };
    };
}
