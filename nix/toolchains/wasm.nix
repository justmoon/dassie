# Hermetic WASM toolchain closure (`wasm32-unknown-unknown` + `wasm-bindgen`).
{
  pkgs,
  tcLib,
  rustToolchain,
  wasmBindgen,
}:
tcLib.mkToolchain {
  name = "wasm";
  inputFiles = [
    "rust-toolchain.toml"
  ];
  paths = [
    rustToolchain
    wasmBindgen
    pkgs.stdenv.cc
    pkgs.llvmPackages.lld
    pkgs.nodejs_26
    pkgs.coreutils
    pkgs.bash
    pkgs.gnutar
    pkgs.gzip
  ];
}
