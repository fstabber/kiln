{
  description = "Kiln, a privacy-first control plane for coding agents";

  inputs.crane.url = "github:ipetkov/crane";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    {
      self,
      crane,
      nixpkgs,
      ...
    }:
    let
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs [
          "x86_64-linux"
          "aarch64-linux"
          "aarch64-darwin"
        ] (system: f nixpkgs.legacyPackages.${system});
      kilnFor =
        pkgs:
        pkgs.callPackage ./packaging/nix/package.nix {
          craneLib = crane.mkLib pkgs;
        };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          kiln = kilnFor pkgs;
        in
        {
          default = kiln;
          kiln-server = kiln.server;
          inherit (kiln) cargoArtifacts;
        }
      );

      nixosModules.kiln-server = import ./packaging/nix/server-module.nix { kilnPackages = self.packages; };
      homeManagerModules.kiln-server = import ./packaging/nix/server-module.nix {
        kilnPackages = self.packages;
        home = true;
      };

      overlays.default = final: _: {
        kiln = kilnFor final;
        kiln-server = (kilnFor final).server;
      };

      devShells = forAllSystems (
        pkgs:
        let
          inherit (pkgs) lib stdenv;

          # GPUI loads these at runtime, so the linker cannot discover them.
          runtimeLibs = with pkgs; [
            libxkbcommon
            vulkan-loader
            wayland
          ];

          # macOS builds with Xcode's compiler and Metal toolchain.
          mkShell = if stdenv.hostPlatform.isDarwin then pkgs.mkShellNoCC else pkgs.mkShell;
        in
        {
          default = mkShell (
            {
              packages = with pkgs; [
                cargo
                clippy
                rust-analyzer
                rustc
                rustfmt
              ];

              RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
            }
            // lib.optionalAttrs stdenv.hostPlatform.isLinux {
              nativeBuildInputs = [ pkgs.pkg-config ];
              KILN_CHROMIUM = lib.getExe pkgs.chromium;

              buildInputs = runtimeLibs ++ [
                pkgs.fontconfig
                pkgs.libxcb
              ];

              # An rpath instead of LD_LIBRARY_PATH, which would leak into every
              # process Kiln spawns.
              "CARGO_TARGET_${stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUSTFLAGS" =
                "-C link-arg=-Wl,-rpath,${lib.makeLibraryPath runtimeLibs}";
            }
            // lib.optionalAttrs stdenv.hostPlatform.isDarwin {
              # The Nix SDK variables would hide Xcode's `metal` from `xcrun`.
              shellHook = ''
                unset DEVELOPER_DIR SDKROOT
              '';
            }
          );
        }
      );
    };
}
