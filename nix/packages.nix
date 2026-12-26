# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

# linedrive (the daemon, the client and the disc index), built with crane, and
# HandBrake with Intel QSV, which nixpkgs builds without.
_: {
  perSystem =
    {
      pkgs,
      lib,
      craneLib,
      ...
    }:
    let
      commonArgs = {
        pname = "linedrive";
        inherit ((lib.importTOML ../Cargo.toml).workspace.package) version;
        src = lib.fileset.toSource {
          root = ../.;
          fileset = lib.fileset.unions [
            ../Cargo.toml
            ../Cargo.lock
            (craneLib.fileset.commonCargoSources ../crates)
            (craneLib.fileset.commonCargoSources ../clients)
            # A test checks the example is valid.
            ../contrib/linedrive.toml
          ];
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
    in
    {
      _module.args.linedriveClippy = craneLib.cargoClippy (
        commonArgs
        // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
        }
      );

      # It talks to Linux's CD-ROM driver.
      packages =
        lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux rec {
          linedrive = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              postInstall = ''
                install -Dm644 ${../data/discs.tsv} $out/share/linedrive/discs.tsv
              '';
              meta = {
                description = "Rips discs, encodes them and files them for Jellyfin";
                homepage = "https://github.com/red-oxide/linedrive";
                license = lib.licenses.gpl3Only;
                mainProgram = "linedrive";
                platforms = lib.platforms.linux;
              };
            }
          );
          default = linedrive;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isx86_64 {
          handbrake-qsv = pkgs.callPackage ../pkgs/handbrake-qsv.nix { };
        };
    };
}
