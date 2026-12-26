# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

# services.linedrive: the daemon, and its client on everyone's PATH.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.services.linedrive;
  toml = pkgs.formats.toml { };
  # Checked when it's built, so a mistake fails the build and not the service.
  configFile = pkgs.runCommand "linedrive.toml" { } ''
    cp ${toml.generate "linedrive-unchecked.toml" cfg.settings} $out
    ${lib.getExe' cfg.package "linedrived"} --config $out check
  '';

  stateDir = "/var/lib/linedrive";
  # Where systemd puts this service's credentials.
  credential = name: "/run/credentials/linedrive.service/${name}";
  secrets = lib.filterAttrs (_: file: file != null) {
    makemkv = cfg.makemkvKeyFile;
    tmdb = cfg.tmdbKeyFile;
    omdb = cfg.omdbKeyFile;
    ntfy = cfg.ntfy.tokenFile;
    opensubtitles-key = cfg.listen.opensubtitles.keyFile;
    opensubtitles-password = cfg.listen.opensubtitles.passwordFile;
  };

  # A string rather than a path, so a secret isn't copied into the store.
  secretOption =
    description:
    mkOption {
      type = types.nullOr types.str;
      default = null;
      inherit description;
    };
in
{
  options.services.linedrive = {
    enable = lib.mkEnableOption "linedrive, which rips discs and files them for Jellyfin";

    package = mkOption {
      type = types.package;
      description = "linedrive to run.";
    };

    makemkvPackage = mkOption {
      type = types.package;
      default = pkgs.makemkv;
      defaultText = lib.literalExpression "pkgs.makemkv";
      description = "MakeMKV (unfree). Old releases stop working, so keep it current.";
    };

    handbrakePackage = mkOption {
      type = types.package;
      default = pkgs.handbrake;
      defaultText = lib.literalExpression "HandBrake with Intel QSV on x86_64, else pkgs.handbrake";
      description = ''
        HandBrake for encoding. QSV also needs the GPU runtime:
        `hardware.graphics.extraPackages = [ pkgs.vpl-gpu-rt ]`.
      '';
    };

    user = mkOption {
      type = types.str;
      default = "linedrive";
      description = ''
        User to run as, which owns the files in the library. Created if left
        as `linedrive`.
      '';
    };

    group = mkOption {
      type = types.str;
      default = "linedrive";
      description = ''
        Group to run as. Its members can use the client. Created if left as
        `linedrive`.
      '';
    };

    drives = mkOption {
      type = types.nonEmptyListOf types.str;
      default = [ "/dev/sr0" ];
      description = "Optical drives to watch.";
    };

    library = {
      movies = mkOption {
        type = types.str;
        example = "/mnt/media/Movies";
        description = "Jellyfin's movie folder. It has to exist: linedrive won't make it.";
      };
      shows = mkOption {
        type = types.str;
        example = "/mnt/media/TV Shows";
        description = "Jellyfin's show folder. It has to exist: linedrive won't make it.";
      };
    };

    names = lib.genAttrs [ "movie" "episode" "extra" ] (
      kind:
      mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "{title}< ({year})>/{title}< ({year})>";
        description = ''
          How to name each ${kind} in the library, without the `.mkv`.
          contrib/linedrive.toml lists the fields. Null is Jellyfin's style
          with TMDb ids.
        '';
      }
    );

    makemkvKeyFile = secretOption "File holding MakeMKV's registration or beta key.";
    lookup = mkOption {
      type = types.nullOr (
        types.enum [
          "tmdb"
          "omdb"
        ]
      );
      default = null;
      description = ''
        Where to look up discs that TheDiscDb doesn't list. Null is the one
        there's a key for, or TMDb if there are both.
      '';
    };
    tmdbKeyFile = secretOption "File holding a TMDb API key or read access token.";
    omdbKeyFile = secretOption "File holding an OMDb API key.";

    listen = {
      enable = lib.mkEnableOption ''
        listening to episodes whose numbers are only guesses, to compare them
        with subtitles before they're filed
      '';

      package = mkOption {
        type = types.package;
        default = pkgs.whisper-cpp;
        defaultText = lib.literalExpression "pkgs.whisper-cpp";
        description = "whisper.cpp, which does the listening.";
      };

      model = mkOption {
        type = types.path;
        default = pkgs.fetchurl {
          url = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.en.bin";
          hash = "sha256-oDd5yG3zMjB19eeWyyzlAp8A7Ihp7uP9+4l6/jbG0AI=";
        };
        defaultText = lib.literalExpression "ggml-base.en.bin (142 MiB)";
        description = "whisper.cpp model. The default only knows English.";
      };

      opensubtitles = {
        keyFile = secretOption ''
          File holding an OpenSubtitles API key. Without one, only subtitles
          already in ${stateDir}/subtitles are used.
        '';
        username = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "OpenSubtitles username.";
        };
        passwordFile = secretOption "File holding the OpenSubtitles password.";
      };
    };

    ntfy = {
      url = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "https://ntfy.example.org/discs";
        description = "ntfy topic to tell when a disc is ready to check, done, or failed.";
      };
      tokenFile = secretOption "File holding an ntfy access token.";
    };

    encode = lib.genAttrs [ "dvd" "bluray" "uhd" ] (
      kind:
      mkOption {
        type = types.nullOr (types.listOf types.str);
        default = null;
        example = [
          "--encoder"
          "qsv_av1_10bit"
          "--quality"
          "28"
          "--all-audio"
          "--aencoder"
          "copy"
        ];
        description = ''
          HandBrakeCLI arguments for ${kind} discs. An empty list keeps
          MakeMKV's lossless copy. Null is linedrive's default: AV1 on the
          CPU, or for uhd the lossless copy.
        '';
      }
    );

    settings = mkOption {
      inherit (toml) type;
      default = { };
      example = {
        stall_minutes = 30;
        staging_dir = "/scratch/linedrive";
      };
      description = "Further settings; see contrib/linedrive.toml.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.lookup == null || cfg."${cfg.lookup}KeyFile" != null;
        message = "services.linedrive.lookup needs that service's key file.";
      }
      {
        assertion = cfg.ntfy.tokenFile == null || cfg.ntfy.url != null;
        message = "services.linedrive.ntfy.tokenFile needs services.linedrive.ntfy.url.";
      }
      {
        assertion =
          let
            inherit (cfg.listen.opensubtitles) keyFile username passwordFile;
          in
          (username == null) == (passwordFile == null) && (username == null || keyFile != null);
        message = "services.linedrive.listen.opensubtitles needs a keyFile, and username and passwordFile together.";
      }
    ];

    services.linedrive.settings = {
      inherit (cfg) drives library;
      state_dir = stateDir;
      staging_dir = lib.mkDefault "${stateDir}/staging";
      disc_index = lib.mkDefault "${cfg.package}/share/linedrive/discs.tsv";
      tools = {
        makemkvcon = lib.getExe' cfg.makemkvPackage "makemkvcon";
        handbrake = lib.getExe' cfg.handbrakePackage "HandBrakeCLI";
        ffprobe = lib.getExe' pkgs.ffmpeg-headless "ffprobe";
      }
      // lib.optionalAttrs cfg.listen.enable {
        ffmpeg = lib.getExe' pkgs.ffmpeg-headless "ffmpeg";
        whisper = lib.getExe' cfg.listen.package "whisper-cli";
      };
      listen = lib.mkIf cfg.listen.enable (
        {
          model = "${cfg.listen.model}";
        }
        // lib.optionalAttrs (cfg.listen.opensubtitles.keyFile != null) {
          opensubtitles = {
            key_file = credential "opensubtitles-key";
          }
          // lib.optionalAttrs (cfg.listen.opensubtitles.username != null) {
            inherit (cfg.listen.opensubtitles) username;
            password_file = credential "opensubtitles-password";
          };
        }
      );
      encode = lib.filterAttrs (_: args: args != null) cfg.encode;
      names = lib.filterAttrs (_: name: name != null) cfg.names;
      makemkv = lib.mkIf (cfg.makemkvKeyFile != null) { key_file = credential "makemkv"; };
      lookup = lib.mkIf (cfg.lookup != null) cfg.lookup;
      tmdb = lib.mkIf (cfg.tmdbKeyFile != null) { key_file = credential "tmdb"; };
      omdb = lib.mkIf (cfg.omdbKeyFile != null) { key_file = credential "omdb"; };
      ntfy = lib.mkIf (cfg.ntfy.url != null) (
        {
          inherit (cfg.ntfy) url;
        }
        // lib.optionalAttrs (cfg.ntfy.tokenFile != null) { token_file = credential "ntfy"; }
      );
    };

    environment.systemPackages = [ cfg.package ];

    users.users = lib.mkIf (cfg.user == "linedrive") {
      linedrive = {
        isSystemUser = true;
        inherit (cfg) group;
      };
    };
    users.groups = lib.mkIf (cfg.group == "linedrive") { linedrive = { }; };

    # MakeMKV talks to drives through /dev/sg*.
    boot.kernelModules = [ "sg" ];

    systemd.services.linedrive = {
      description = "linedrive disc ripper";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # MakeMKV keeps its settings in ~/.MakeMKV.
      environment.HOME = stateDir;

      serviceConfig = {
        Type = "notify";
        ExecStart = "${lib.getExe' cfg.package "linedrived"} --config ${configFile}";
        LoadCredential = lib.mapAttrsToList (name: file: "${name}:${file}") secrets;
        Restart = "on-failure";
        RestartSec = 5;

        User = cfg.user;
        Group = cfg.group;
        # The drives, and the GPU for encoding.
        SupplementaryGroups = [
          "cdrom"
          "render"
          "video"
        ];
        StateDirectory = "linedrive";
        StateDirectoryMode = "0750";
        RuntimeDirectory = "linedrive";
        RuntimeDirectoryMode = "0750";

        # Encoding is hours of work nobody is waiting on.
        Nice = 10;
        IOSchedulingClass = "idle";

        CapabilityBoundingSet = "";
        DevicePolicy = "closed";
        DeviceAllow = [
          "block-sr rw"
          "char-sg rw"
          "char-drm rw"
        ];
        LockPersonality = true;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        # Not "strict": that needs the library in ReadWritePaths, and a
        # network share that's away would then keep the service from starting.
        ProtectSystem = "full";
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
      };
    };
  };
}
