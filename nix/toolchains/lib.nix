# Shared helpers for per-toolchain manifests under `nix/toolchains/<name>.nix`.
{ pkgs }:
let
  root = ../..;
  hashFiles =
    files:
    builtins.listToAttrs (
      map (p: {
        name = p;
        value = builtins.hashFile "sha256" (root + "/${p}");
      }) (pkgs.lib.unique (pkgs.lib.sort (a: b: a < b) files))
    );

  baseInputFiles = [
    "flake.lock"
    "flake.nix"
    "nix/toolchains/default.nix"
    "nix/toolchains/lib.nix"
  ];

  mkToolchain =
    {
      name,
      paths,
      inputFiles ? [ ],
      specFile ? "nix/toolchains/${name}.nix",
    }:
    let
      env = pkgs.symlinkJoin {
        name = "vbuild-toolchain-${name}";
        inherit paths;
      };
      closure = pkgs.closureInfo { rootPaths = [ env ]; };
      allInputFiles = baseInputFiles ++ [ specFile ] ++ inputFiles;
      inputHashes = hashFiles allInputFiles;
      json =
        pkgs.runCommand "vbuild-toolchain-${name}.json"
          {
            nativeBuildInputs = [ pkgs.jq ];
            tcName = name;
            tcSystem = pkgs.stdenv.hostPlatform.system;
            tcBin = "${env}/bin";
            tcPaths = "${closure}/store-paths";
            tcInputHashes = builtins.toJSON inputHashes;
          }
          ''
            jq -Rn \
              --arg name "$tcName" \
              --arg system "$tcSystem" \
              --arg bin "$tcBin" \
              --argjson ih "$tcInputHashes" \
              '[inputs | select(length > 0)] | sort | unique |
               {
                 version: 2,
                 name: $name,
                 system: $system,
                 bin_dir: $bin,
                 store_paths: .,
                 input_hashes: $ih
               }' \
              < "$tcPaths" > "$out"
          '';
    in
    json;
in
{
  inherit mkToolchain;
}
