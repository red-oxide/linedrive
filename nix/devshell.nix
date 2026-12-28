# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

_: {
  perSystem =
    {
      pkgs,
      config,
      craneLib,
      ...
    }:
    {
      # The toolchain the packages build with, and what `just` recipes call.
      # HandBrake and ffprobe are for running the daemon by hand; MakeMKV is
      # unfree, so bring your own.
      devShells.default = craneLib.devShell {
        packages = [
          config.treefmt.build.wrapper
          pkgs.cargo-deny
          pkgs.ffmpeg-headless
          (config.packages.handbrake-qsv or pkgs.handbrake)
          pkgs.just
          pkgs.reuse
        ];
      };

      formatter = config.treefmt.build.wrapper;
    };
}
