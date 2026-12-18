# Kiln built from this checkout. Nix builds never check for updates: update
# them by updating the flake input.
{
  lib,
  craneLib,
  runCommand,
  stdenv,
  rustPlatform,
  pkg-config,
  fontconfig,
  freetype,
  libxcb,
  libxkbcommon,
  vulkan-loader,
  wayland,
  chromium,
}:

let
  root = ../..;
  # GPUI opens these at run time, so the linker cannot discover them.
  runtimeLibs = [
    libxkbcommon
    vulkan-loader
    wayland
  ];
  inherit ((lib.importTOML (root + "/Cargo.toml")).workspace.package) version;

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/Cargo.toml")
      (root + "/Cargo.lock")
      (root + "/crates")
      (root + "/docs/examples")
      (root + "/packaging/icons")
      (root + "/packaging/linux/kiln.desktop")
      (root + "/packaging/macos/Info.plist")
    ];
  };

  # Release-please changes the workspace version in both Cargo.toml and Cargo.lock.
  # Give the dummy workspace a fixed version so that a release can reuse its dependencies.
  dummyVersion = "0.0.0";
  lock = builtins.readFile (root + "/Cargo.lock");
  workspacePackages = builtins.filter (package: !(package ? source)) (builtins.fromTOML lock).package;
  lockEntry = package: release: ''
    [[package]]
    name = "${package.name}"
    version = "${release}"
  '';
  dummyLock = builtins.replaceStrings (map (
    package: lockEntry package package.version
  ) workspacePackages) (map (package: lockEntry package dummyVersion) workspacePackages) lock;

  vendor = rustPlatform.importCargoLock {
    lockFileContents = dummyLock;
    # Fixed-output fetches keep Git checkouts out of evaluation on a cache hit.
    outputHashes = {
      "gpui-0.2.2" = "sha256-exlXazwzBTm367MS1qMWCKazE6yZKGdt2LWhDvWeVaU=";
      "oo7-0.6.0" = "sha256-QXblWsnq+graWOSW0iA8pUzpwizDLi/kOSWDdSQVZ/0=";
      "wasm_thread-0.3.3" = "sha256-+lRLCIk0S6Y5ORYjDKsYYHia2FtoSoh+rWkQh7mnPBE=";
      "wgpu-30.0.0" = "sha256-OqPeK1cr3OSZgIl+F3GMuXWz31PxFoOO0u4INN9GmgM=";
      "xim-ctext-0.3.0" = "sha256-pRT4Sz1JU9ros47/7pmIW9kosWOGMOItcnNd+VrvnpE=";
      "zed-font-kit-0.14.1-zed" = "sha256-KXygi0olNQi5yM8eaJVykNDtbPMDjT+cWPBF8UrtXR4=";
      "zed-scap-0.0.8-zed" = "sha256-WVcjceVESUhPKL9z/1y+l/vmtHRJS4EecaMOaVN686o=";
    };
  };

  cargoVendorDir = runCommand "kiln-cargo-vendor" { } (
    ''
      mkdir -p "$out"
      ln -s ${vendor}/* "$out/"
      substitute ${vendor}/.cargo/config.toml "$out/config.toml" \
        --replace-fail 'directory = "cargo-vendor-dir"' "directory = \"$out\""
    ''
    + lib.optionalString stdenv.hostPlatform.isDarwin ''
      # gpui_apple's build script reads shaders from its sibling at ../gpui.
      rm "$out"/gpui_apple-*
      cp -RL ${vendor}/gpui_apple-* "$out/"
      ln -s ${vendor}/gpui-[0-9]* "$out/gpui"
    ''
  );

  commonArgs = {
    pname = "kiln";
    inherit cargoVendorDir;
    doCheck = false;
    cargoExtraArgs =
      "--locked --package kiln-app"
      # The sandbox has no Xcode, so Metal shaders compile when Kiln starts.
      + lib.optionalString stdenv.hostPlatform.isDarwin " --features runtime-shaders";

    nativeBuildInputs = lib.optional stdenv.hostPlatform.isLinux pkg-config;
    buildInputs = lib.optionals stdenv.hostPlatform.isLinux (
      runtimeLibs
      ++ [
        fontconfig
        freetype
        libxcb
      ]
    );
  };

  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      version = dummyVersion;
      cargoLockContents = dummyLock;
      dummySrc = craneLib.mkDummySrc {
        src = lib.cleanSourceWith {
          inherit src;
          name = "source";
          filter = path: _: baseNameOf path != "Cargo.lock";
        };
        cleanCargoTomlFilter =
          path:
          craneLib.filters.cargoTomlDefault path
          &&
            path != [
              "workspace"
              "package"
              "version"
            ];
        extraDummyScript = ''
          sed -i '/^\[workspace\.package\]$/a version = "${dummyVersion}"' "$out/Cargo.toml"
        '';
      };
      buildPhaseCargoCommand = "cargoWithProfile build ${commonArgs.cargoExtraArgs}";
    }
  );

  # The headless server links none of the GUI libraries and builds its own,
  # much smaller, dependency set.
  server = craneLib.buildPackage {
    pname = "kiln-server";
    inherit src version cargoVendorDir;
    doCheck = false;
    cargoExtraArgs = "--locked --package kiln-server";
    meta = {
      description = "Self-hosted Kiln Server that keeps coding agents running";
      homepage = "https://github.com/fstabber/kiln";
      license = lib.licenses.asl20;
      mainProgram = "kiln-server";
      platforms = lib.platforms.linux ++ lib.platforms.darwin;
    };
  };
in
craneLib.buildPackage (
  commonArgs
  // {
    inherit src version cargoArtifacts;
    KILN_CHROMIUM = lib.optionalString stdenv.hostPlatform.isLinux (lib.getExe chromium);
    passthru = { inherit cargoArtifacts server; };

    postInstall =
      lib.optionalString stdenv.hostPlatform.isLinux ''
        install -Dm644 packaging/linux/kiln.desktop $out/share/applications/kiln.desktop
        install -Dm644 packaging/icons/kiln.png $out/share/icons/hicolor/512x512/apps/kiln.png
      ''
      + lib.optionalString stdenv.hostPlatform.isDarwin ''
        app=$out/Applications/Kiln.app/Contents
        mkdir -p $app/MacOS $app/Resources
        ln -s $out/bin/kiln $app/MacOS/kiln
        cp packaging/icons/kiln.icns $app/Resources/kiln.icns
        sed "s/@VERSION@/''${version%%-*}/g" packaging/macos/Info.plist > $app/Info.plist
      '';

    postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
      patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/kiln
    '';

    meta = {
      description = "A privacy-first control plane for coding agents";
      homepage = "https://github.com/fstabber/kiln";
      license = lib.licenses.asl20;
      mainProgram = "kiln";
      platforms = lib.platforms.linux ++ lib.platforms.darwin;
    };
  }
)
