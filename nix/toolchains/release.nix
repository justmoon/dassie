# Hermetic release & deploy-effect toolchain closure for vbuild-ci
# (cross-compiling static musl x86_64 + aarch64 release binaries, signing with
# minisign, and publishing releases / dassie.land via Vorstand Deploy).
{
  pkgs,
  tcLib,
}:
let
  releaseRustToolchain = (pkgs.rust-bin.fromRustupToolchainFile ../../rust-toolchain.toml).override {
    targets = [
      "x86_64-unknown-linux-musl"
      "aarch64-unknown-linux-musl"
    ];
  };
  muslX64CC = pkgs.pkgsCross.musl64.stdenv.cc;
  muslArm64CC = pkgs.pkgsCross.aarch64-multiplatform-musl.stdenv.cc;
  releaseSupport = pkgs.runCommand "vbuild-release-support" { } ''
    mkdir -p "$out/share/vbuild"
    ln -s ${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt "$out/share/vbuild/ca-bundle.crt"
  '';
in
tcLib.mkToolchain {
  name = "release";
  inputFiles = [
    "nix/toolchains/release.nix"
    "rust-toolchain.toml"
  ];
  paths = [
    releaseRustToolchain
    pkgs.stdenv.cc
    muslX64CC
    muslArm64CC
    pkgs.llvmPackages.lld
    pkgs.nodejs_26
    pkgs.minisign
    pkgs.curl
    pkgs.jq
    pkgs.cacert
    releaseSupport
    pkgs.gnutar
    pkgs.gzip
    pkgs.coreutils
    pkgs.bash
    pkgs.gawk
    pkgs.gnugrep
    pkgs.gnused
    pkgs.diffutils
    pkgs.findutils
  ];
}
