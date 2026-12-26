# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

# The package (its tests run in the build), Clippy, the licenses, and the
# module in a VM: a real optical drive (QEMU's) and a real HandBrake, with a
# stand-in for MakeMKV, which is unfree.
{ self, ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      config,
      linedriveClippy,
      ...
    }:
    {
      checks = {
        reuse = pkgs.runCommand "linedrive-reuse-lint" { nativeBuildInputs = [ pkgs.reuse ]; } ''
          cd ${self}
          reuse lint
          touch $out
        '';
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        inherit (config.packages) linedrive;
        clippy = linedriveClippy;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isx86_64 {
        handbrake-qsv =
          pkgs.runCommand "linedrive-handbrake-qsv-check"
            {
              nativeBuildInputs = [ config.packages.handbrake-qsv ];
            }
            ''
              # Built with QSV, HandBrake probes for it on start and logs
              # "qsv: ..." (here: not available). Without, there's no probe.
              HOME=$TMPDIR HandBrakeCLI --help 2>&1 | grep -q 'qsv: '
              touch $out
            '';

        module =
          let
            movie = pkgs.runCommand "movie.mkv" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
              ffmpeg -f lavfi -i testsrc2=s=320x180:r=24:d=30 -f lavfi -i sine=440:d=30 \
                -c:v mpeg4 -c:a ac3 -f matroska $out
            '';
            iso = pkgs.runCommand "disc.iso" { nativeBuildInputs = [ pkgs.xorriso ]; } ''
              mkdir disc && echo hello > disc/hello
              xorriso -as mkisofs -V TEST_MOVIE -o $out disc
            '';
            makemkv = pkgs.writeShellScriptBin "makemkvcon" ''
              # The service has to be able to read the drive itself.
              head -c 2048 /dev/sr0 > /dev/null || exit 1
              case "$*" in
              *" info "*)
                echo 'CINFO:1,6206,"DVD disc"'
                echo 'CINFO:32,0,"TEST_MOVIE"'
                echo 'TINFO:0,9,0,"0:00:30"'
                echo 'TINFO:0,11,0,"1000000"'
                echo 'TINFO:0,16,0,"01"'
                ;;
              *" mkv "*) cp ${movie} "''${@: -1}/title_t00.mkv" ;;
              esac
            '';
          in
          pkgs.testers.runNixOSTest {
            name = "linedrive";
            nodes.machine = {
              imports = [ self.nixosModules.default ];
              virtualisation.qemu.options = [
                "-drive if=none,id=disc,media=cdrom,readonly=on,file=${iso}"
                "-device virtio-scsi-pci,id=discbus"
                "-device scsi-cd,bus=discbus.0,drive=disc"
              ];
              boot.kernelModules = [
                "virtio_scsi"
                "sr_mod"
              ];
              environment.etc."makemkv-key".text = "T-test";
              users.users.alice = {
                isNormalUser = true;
                extraGroups = [ "linedrive" ];
              };
              users.users.bob.isNormalUser = true;
              systemd.tmpfiles.rules = [ "d /srv/Movies 0755 linedrive linedrive" ];
              services.linedrive = {
                enable = true;
                makemkvPackage = makemkv;
                handbrakePackage = pkgs.handbrake;
                makemkvKeyFile = "/etc/makemkv-key";
                library = {
                  movies = "/srv/Movies";
                  shows = "/srv/Shows";
                };
                names.movie = "{title}< ({year})>/Main - {title}";
                settings.min_title_seconds = 10;
              };
            };
            testScript = ''
              machine.wait_for_unit("linedrive.service")
              machine.wait_until_succeeds("su alice -c 'linedrive status' | grep 'Test Movie: ready to check'")
              machine.fail("su bob -c 'linedrive status'")
              machine.succeed("grep -q T-test /var/lib/linedrive/.MakeMKV/settings.conf")

              machine.succeed("su alice -c 'linedrive approve 1'")
              machine.wait_until_succeeds("su alice -c 'linedrive status' | grep 'in the library'")
              machine.succeed("test -s '/srv/Movies/Test Movie/Main - Test Movie.mkv'")
              # It opened the tray.
              machine.wait_until_succeeds("su alice -c 'linedrive status' | grep 'sr0: no disc'")
            '';
          };
      };
    };
}
