# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

# Exports the NixOS module with this flake's packages as defaults. The module
# itself lives in ../modules because devfmt loads every file in this directory
# as a flake-parts module.
{ self, lib, ... }:
let
  linedrive =
    { pkgs, ... }:
    let
      packages = self.packages.${pkgs.stdenv.hostPlatform.system};
    in
    {
      imports = [ ../modules/nixos.nix ];
      services.linedrive = {
        package = lib.mkDefault packages.linedrive;
        handbrakePackage = lib.mkIf (packages ? handbrake-qsv) (lib.mkDefault packages.handbrake-qsv);
      };
    };
in
{
  flake.nixosModules = {
    inherit linedrive;
    default = linedrive;
  };
}
