# Hermetic Rust toolchain closure for vbuild-ci.
{
  pkgs,
  tcLib,
  rustToolchain,
}:
tcLib.mkToolchain {
  name = "rust";
  inputFiles = [
    "rust-toolchain.toml"
  ];
  paths = [
    rustToolchain
    pkgs.cargo-deny
    pkgs.systemd
    pkgs.stdenv.cc
    pkgs.llvmPackages.lld
    pkgs.pkg-config
    pkgs.git
    pkgs.gnugrep
    pkgs.gnused
    pkgs.findutils
    pkgs.diffutils
    pkgs.gawk
    pkgs.coreutils
    pkgs.bash
    pkgs.gnutar
    pkgs.gzip
  ];
}
