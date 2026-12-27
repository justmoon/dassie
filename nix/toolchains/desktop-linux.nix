# Hermetic Linux desktop (Tauri / WebKitGTK) Rust toolchain closure for
# `crates/dassie-desktop`.
{
  pkgs,
  tcLib,
  rustToolchain,
}:
let
  desktopLibDeps = pkgs.lib.closePropagation [
    pkgs.gtk3
    pkgs.webkitgtk_4_1
    pkgs.libsoup_3
    pkgs.glib
    pkgs.libayatana-appindicator
    pkgs.dbus
  ];
  desktopLibOutputs = builtins.concatMap (
    p:
    pkgs.lib.unique [
      p
      (pkgs.lib.getDev p)
      (pkgs.lib.getLib p)
    ]
  ) desktopLibDeps;
  pkgConfigSearchPath = pkgs.lib.makeSearchPathOutput "dev" "lib/pkgconfig" desktopLibOutputs
    + ":"
    + pkgs.lib.makeSearchPathOutput "dev" "share/pkgconfig" desktopLibOutputs
    + ":"
    + pkgs.lib.makeSearchPath "lib/pkgconfig" desktopLibOutputs
    + ":"
    + pkgs.lib.makeSearchPath "share/pkgconfig" desktopLibOutputs;
  pkgConfigWrapped = pkgs.writeShellScriptBin "pkg-config" ''
    export PKG_CONFIG_PATH="${pkgConfigSearchPath}''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    exec ${pkgs.pkg-config}/bin/pkg-config "$@"
  '';
in
tcLib.mkToolchain {
  name = "desktop-linux";
  inputFiles = [
    "nix/desktop-libs.nix"
    "nix/toolchains/desktop-linux.nix"
    "rust-toolchain.toml"
  ];
  paths = [
    rustToolchain
    pkgs.stdenv.cc
    pkgs.llvmPackages.lld
    pkgConfigWrapped
    pkgs.git
    pkgs.gnugrep
    pkgs.gnused
    pkgs.findutils
    pkgs.diffutils
    pkgs.coreutils
    pkgs.bash
  ]
  ++ desktopLibOutputs;
}
