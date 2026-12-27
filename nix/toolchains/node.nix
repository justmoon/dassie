# Hermetic Node / pnpm toolchain closure for vbuild-ci (formatting, linting,
# type-checking, proto lint, unit tests, and E2E tests).
{
  pkgs,
  tcLib,
  rustToolchain,
}:
let
  dprintJson = builtins.readFile ../../dprint.json;
  dprintPlugins = (builtins.fromJSON dprintJson).plugins;
  dprintPlugin =
    plugin:
    let
      m = builtins.match "(https://.*)@([0-9a-f]{64})" plugin;
    in
    assert pkgs.lib.assertMsg (m != null) "dprint.json: ${plugin} has no checksum (<url>@<sha256>)";
    pkgs.fetchurl {
      url = builtins.elemAt m 0;
      sha256 = builtins.elemAt m 1;
    };
  dprintConfig = pkgs.writeText "dprint.json" (
    builtins.replaceStrings dprintPlugins (map (p: "${dprintPlugin p}") dprintPlugins) dprintJson
  );
  dprintCache = pkgs.runCommand "vbuild-dprint-cache" { } ''
    mkdir -p "$out"
  '';
  fontsConf = pkgs.makeFontsConf {
    fontDirectories = [ pkgs.dejavu_fonts ];
  };
  dprintSupport = pkgs.runCommand "vbuild-dprint-support" { } ''
    mkdir -p "$out/share/vbuild"
    ln -s ${dprintConfig} "$out/share/vbuild/dprint.json"
    ln -s ${dprintCache} "$out/share/vbuild/dprint-cache"
    ln -s ${fontsConf} "$out/share/vbuild/fonts.conf"
  '';
in
tcLib.mkToolchain {
  name = "node";
  inputFiles = [
    ".oxlintrc.json"
    "dprint.json"
    "rust-toolchain.toml"
  ];
  paths = [
    pkgs.nodejs_26
    pkgs.pnpm_11
    pkgs.dprint
    pkgs.oxlint
    pkgs.buf
    pkgs.chromium
    pkgs.pebble
    pkgs.systemd
    pkgs.mkcert
    pkgs.minisign
    rustToolchain
    pkgs.which
    pkgs.git
    pkgs.gnugrep
    pkgs.gnused
    pkgs.findutils
    pkgs.gawk
    dprintSupport
    pkgs.coreutils
    pkgs.bash
  ];
}
