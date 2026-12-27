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
  ];
  desktopLibOutputs = builtins.concatMap (
    p:
    pkgs.lib.unique [
      p
      (pkgs.lib.getDev p)
      (pkgs.lib.getLib p)
    ]
  ) desktopLibDeps;
in
tcLib.mkToolchain {
  name = "desktop-linux";
  inputFiles = [
    "nix/desktop-libs.nix"
    "rust-toolchain.toml"
  ];
  paths = [
    rustToolchain
    pkgs.stdenv.cc
    pkgs.llvmPackages.lld
    pkgs.pkg-config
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
