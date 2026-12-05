# Kiln built from this checkout. Nix builds never check for updates: update
# them by updating the flake input.
{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  fontconfig,
  freetype,
  libxcb,
  libxkbcommon,
  vulkan-loader,
  wayland,
}:

let
  root = ../..;
  # GPUI opens these at run time, so the linker cannot discover them.
  runtimeLibs = [
    libxkbcommon
    vulkan-loader
    wayland
  ];
in
rustPlatform.buildRustPackage {
  pname = "kiln";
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

  cargoLock = {
    lockFile = root + "/Cargo.lock";
    # GPUI and its forks of a few crates come from Git.
    allowBuiltinFetchGit = true;
  };

  # gpui_apple's build script reads its sibling at ../gpui, which vendoring renames.
  postPatch = ''
    ln -s "$(echo "$cargoDepsCopy"/gpui-[0-9]*)" "$cargoDepsCopy/gpui"
  '';

  cargoBuildFlags = [ "-p" "kiln-app" ];
  # The sandbox has no Xcode, so Metal shaders compile when Kiln starts.
  buildFeatures = lib.optional stdenv.hostPlatform.isDarwin "runtime-shaders";
  # The tests drive git and agents; run them with `cargo test` instead.
  doCheck = false;

  nativeBuildInputs = lib.optional stdenv.hostPlatform.isLinux pkg-config;
  buildInputs = lib.optionals stdenv.hostPlatform.isLinux (
    runtimeLibs
    ++ [
      fontconfig
      freetype
      libxcb
    ]
  );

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
