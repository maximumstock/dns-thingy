{
  description = "dns-thingy";

  inputs = {
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
        };

      in
      {
        devShells.default = import ./shell.nix { inherit pkgs; };
        devShells.ci = import ./ci.nix { inherit pkgs; };
        formatter = pkgs.nixpkgs-fmt;

        packages = {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "dns-block-tokio"; # should match the binary name in Cargo.toml
            version = "0.2.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            # nixpkgs forces system libraries by default (AWS_LC_SYS_USE_SYSTEM=1).
            # aws-lc-sys must build its bundled AWS-LC, as before the flake update.
            dontCargoUseSystemLibs = true;

            meta.mainProgram = "dns-block-tokio";
          };
        };
      }

    );
}
