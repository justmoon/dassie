# Per-toolchain v2 JSON manifests for vbuild-ci (`vbuildToolchains.<system>.<name>`).
{
  pkgs,
  rustToolchain,
  wasmBindgen,
}:
let
  tcLib = import ./lib.nix { inherit pkgs; };
in
{
  rust = import ./rust.nix { inherit pkgs tcLib rustToolchain; };
  desktop-linux = import ./desktop-linux.nix { inherit pkgs tcLib rustToolchain; };
  wasm = import ./wasm.nix { inherit pkgs tcLib rustToolchain wasmBindgen; };
  node = import ./node.nix { inherit pkgs tcLib rustToolchain; };
  release = import ./release.nix { inherit pkgs tcLib; };
}
