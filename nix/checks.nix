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
    let
      iso = pkgs.runCommand "disc.iso" { nativeBuildInputs = [ pkgs.xorriso ]; } ''
        mkdir disc && echo hello > disc/hello
        xorriso -as mkisofs -V TEST_MOVIE -o $out disc
      '';
      # An optical drive with a disc in it.
      drive = [
        "-drive if=none,id=disc,media=cdrom,readonly=on,file=${iso}"
        "-device virtio-scsi-pci,id=discbus"
        "-device scsi-cd,bus=discbus.0,drive=disc"
      ];
    in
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
              virtualisation.qemu.options = drive;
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
                handbrakePackage = config.packages.handbrake-qsv;
                makemkvKeyFile = "/etc/makemkv-key";
                library = {
                  movies = "/srv/Movies";
                  shows = "/srv/Shows";
                };
                names.movie = "{title}< ({year})>/Main - {title}";
                settings.min_title_seconds = 10;
              };
              environment.systemPackages = [ pkgs.jq ];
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

        # Real speech, a real Whisper and a real drive: a disc with its two
        # episodes the wrong way round comes out right.
        listen =
          let
            # Public domain: Kennedy, from whisper.cpp's samples, and Lincoln,
            # read by a synthesizer.
            kennedy = "And so, my fellow Americans: ask not what your country can do for you, ask what you can do for your country.";
            lincoln = "Four score and seven years ago our fathers brought forth on this continent a new nation, conceived in liberty, and dedicated to the proposition that all men are created equal.";
            srt = text: pkgs.writeText "episode.srt" "1\n00:00:01,000 --> 00:00:20,000\n${text}\n";
            episodes = pkgs.runCommand "episodes" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
              mkdir $out
              tar -xf ${pkgs.whisper-cpp.src} --wildcards '*/samples/jfk.wav' --strip-components=2 2>/dev/null ||
                cp ${pkgs.whisper-cpp.src}/samples/jfk.wav .
              ${lib.getExe pkgs.espeak-ng} -s 140 -w lincoln.wav ${lib.escapeShellArg lincoln}
              i=0
              for speech in lincoln jfk; do
                ffmpeg -f lavfi -i testsrc2=s=320x180:r=24:d=30 -i $speech.wav \
                  -filter_complex '[1:a]aresample=48000,apad=whole_dur=30[a]' -map 0:v -map '[a]' \
                  -metadata:s:a:0 language=eng -c:v mpeg4 -c:a ac3 -t 30 -f matroska $out/$i.mkv
                i=$((i + 1))
              done
            '';
            makemkv = pkgs.writeShellScriptBin "makemkvcon" ''
              case "$*" in
              *" info "*)
                echo 'CINFO:1,6206,"DVD disc"'
                echo 'CINFO:32,0,"TEST_SHOW_S1_D1"'
                for i in 0 1; do
                  echo "TINFO:$i,9,0,\"0:00:30\""
                  echo "TINFO:$i,11,0,\"100000$i\""
                  echo "TINFO:$i,16,0,\"0$i\""
                done
                ;;
              *" mkv "*) cp ${episodes}/"''${@: -2:1}.mkv" "''${@: -1}/title.mkv" ;;
              esac
            '';
          in
          pkgs.testers.runNixOSTest {
            name = "linedrive-listen";
            nodes.machine = {
              imports = [ self.nixosModules.default ];
              virtualisation = {
                memorySize = 2048;
                qemu.options = drive;
              };
              boot.kernelModules = [
                "virtio_scsi"
                "sr_mod"
              ];
              systemd.tmpfiles.rules = [ "d /srv/Shows 0755 linedrive linedrive" ];
              services.linedrive = {
                enable = true;
                makemkvPackage = makemkv;
                handbrakePackage = config.packages.handbrake-qsv;
                library = {
                  movies = "/srv/Movies";
                  shows = "/srv/Shows";
                };
                listen.enable = true;
                settings.min_title_seconds = 10;
              };
              environment.systemPackages = [ pkgs.jq ];
            };
            testScript = ''
              machine.wait_for_unit("linedrive.service")
              folder = "'/var/lib/linedrive/subtitles/Test Show'"
              machine.succeed(f"mkdir -p {folder}")
              machine.succeed(f"cp ${srt kennedy} {folder}/S01E01.srt")
              machine.succeed(f"cp ${srt lincoln} {folder}/S01E02.srt")
              machine.succeed("chown -R linedrive /var/lib/linedrive/subtitles")
              machine.wait_until_succeeds("linedrive status | grep 'ready to check'")
              machine.succeed("linedrive approve 1")
              machine.wait_until_succeeds("linedrive status | grep 'check the episode numbers'", timeout=600)
              print(machine.succeed("linedrive log 1"))
              titles = "linedrive status --json | jq -c '[.jobs[0].titles[] | [.assignment.number, .sure]]'"
              machine.succeed(f"{titles} | grep -Fx '[[2,true],[1,true]]'")
              machine.succeed("linedrive approve 1")
              machine.wait_until_succeeds("linedrive status | grep 'in the library'")
              machine.succeed("test -s '/srv/Shows/Test Show/Season 01/Test Show S01E02.mkv'")
            '';
          };
      };
    };
}
