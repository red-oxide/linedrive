<!--
SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
SPDX-License-Identifier: GPL-3.0-only
-->

# linedrive

Put a disc in, check what linedrive makes of it, and approve it. It rips the
disc, encodes it and files it where Jellyfin expects it. Named for what you do
to a baseball, and for the drive.

It's a daemon (`linedrived`) next to the optical drive and a terminal client
(`linedrive`). DVDs, Blu-rays and 4K Blu-rays, movies and shows. No CDs.

## What it does

- **Nothing is ripped until you approve it.** You see every title, what it will
  become, and which parts are guesses.
- **Knows thousands of discs.** [TheDiscDb](https://github.com/TheDiscDb/data)
  lists which title is which episode, movie or extra on about 7,500 of them. The
  list ships with linedrive, so looking a disc up doesn't go online.
- **Works out the rest.** For other discs it uses the label, TMDb or OMDb, the disc's own
  "play all" order, runtimes, and where the previous disc ended.
- **Never starts over.** Each title's progress is saved after every step. A failed
  encode is retried without the disc, and a scratched title doesn't cost you the
  others. If a finished rip or encode is damaged since, the title goes back to
  the last step that's still good.
- **Doesn't get stuck.** A tool that goes silent is stopped, and the error says
  which one and why.
- **Checks the results.** HandBrake reports success on a rip that was cut short,
  so each file's length is compared with the disc's.
- **Names files so Jellyfin can't mistake them.** Folders carry the TMDb id, as in
  `Heat (1995) [tmdbid-949]`. If the library already has a folder for that id, new
  episodes go there.
- **Handles the library going away.** Files are copied under a hidden name and
  then renamed. If the share isn't mounted, it tries again every ten minutes
  rather than filling the local disk.

## NixOS

Pin `github:red-oxide/linedrive`, import `nixosModules.default`, then:

```nix
{
  services.linedrive = {
    enable = true;
    library = {
      movies = "/mnt/media/Movies";
      shows = "/mnt/media/TV Shows";
    };
    makemkvKeyFile = "/run/secrets/makemkv-key";
    tmdbKeyFile = "/run/secrets/tmdb-key";
    ntfy.url = "https://ntfy.example.org/discs";

    # AV1 on an Intel Arc GPU, keeping the audio as it is.
    encode.bluray = [
      "--encoder" "qsv_av1_10bit"
      "--quality" "28"
      "--all-audio"
      "--aencoder" "copy"
      "--audio-fallback" "opus"
      "--all-subtitles"
      "--markers"
    ];
  };
  hardware.graphics.extraPackages = [ pkgs.vpl-gpu-rt ];
  users.users.you.extraGroups = [ "linedrive" ];
}
```

MakeMKV is unfree, so allow it in nixpkgs. On x86_64 the HandBrake used is built
with Intel QSV, which nixpkgs leaves out. The options are described in
[`modules/nixos.nix`](modules/nixos.nix), and every setting in
[`contrib/linedrive.toml`](contrib/linedrive.toml).

4K discs keep their original video unless you set `encode.uhd`, because encoding
can lose their HDR. They also need a drive that MakeMKV can read them with.

## TMDb or OMDb

Discs that TheDiscDb doesn't list are looked up online, with a free key for either
[TMDb](https://www.themoviedb.org/settings/api) (`tmdbKeyFile`) or
[OMDb](https://www.omdbapi.com/apikey.aspx) (`omdbKeyFile`). With both, OMDb is used
unless `lookup = "tmdb"`.

| | TMDb | OMDb |
| ----------------------------- | --------------- | ---------------------- |
| Folders carry | `[tmdbid-949]` | `[imdbid-tt0113277]` |
| Movies and episode names | yes | yes |
| How long each episode runs | yes | no |

Episode lengths help to work out which episodes a disc holds, so TMDb guesses better
where they vary. Where they don't, as with most sitcoms, it makes little difference.

## Names

By default, files are named the way Jellyfin suggests, with TMDb ids:

```text
Heat (1995) [tmdbid-949]/Heat (1995) [tmdbid-949].mkv
The Wire (2002) [tmdbid-1438]/Season 01/The Wire (2002) S01E02 - The Detail.mkv
Heat (1995) [tmdbid-949]/extras/Making Of.mkv
```

Templates change that. `<Angle brackets>` hold parts to leave out when a field in
them is empty, and `{season:02}` pads with zeros:

```nix
services.linedrive.names = {
  movie = "{title}< ({year})>< {{tmdb-{tmdb}}}>/{title}< ({year})>";
  episode = "{title}/Season {season}/{season}x{episode:02}< {name}>";
};
```

[`contrib/linedrive.toml`](contrib/linedrive.toml) lists the fields. A mistake in a
template fails the NixOS build; elsewhere, `linedrived check` finds it and shows
examples. If the library already has a folder with the TMDb or IMDb id in its name, that
folder is used whatever the template says.

## Using it

Run `linedrive`, or `ssh -t` to the machine and run it there. `enter` opens a
job, `a` approves it, and `?` lists the keys. To correct it:

- `s` searches, and `n` takes a name you type.
- `S` sets the season and first episode: `3 5` is season 3 from episode 5.
- `[` and `]` swap episodes, `+` and `-` change the number, `space` skips.
- `x` files a title as an extra, under its known name if it has one.

If a title fails, `r` tries it again. To go on with the others, move to it and
press `space`, or run `linedrive skip <job>`. It's remembered: after cleaning the
disc, press `r` on the finished job, then put the disc in, and only that title is
ripped.

`linedrive status`, `approve`, `retry`, `skip`, `cancel`, `eject` and `log` do the same
from scripts; `status --json` is for programs.

## How good are the guesses?

Tried against the 3,700 single-season TV discs in TheDiscDb, pretending they
weren't listed, with the first episode known and runtimes rounded as TMDb does:

- 80% of episodes were right, and 68% of discs were right throughout.
- Matches not marked `?` were right 97% of the time, but only 3% of episodes get
  one: most shows' episodes are too alike in length to be sure.

So check the order of discs that aren't listed. TMDb's real runtimes are rougher
than these, so expect a little worse. Or have linedrive check it:

## Listening

With `listen.enable`, linedrive listens to episodes whose numbers are only
guesses. Once the disc is ripped, it reads each one's captions if the disc has them
as text, and otherwise transcribes six minutes of it with
[whisper.cpp](https://github.com/ggml-org/whisper.cpp), on your machine, and
compares that with the season's subtitles. If the numbers were right, the files are
filed. If not, or if it can't tell, it puts right what it can and asks you before
filing.

```nix
services.linedrive.listen = {
  enable = true;
  opensubtitles = {
    keyFile = "/run/secrets/opensubtitles-key";
    username = "you";
    passwordFile = "/run/secrets/opensubtitles-password";
  };
};
```

The subtitles come from [OpenSubtitles](https://www.opensubtitles.com), which limits
how many a free account may download a day. linedrive downloads as few as it can and
keeps them. If they run out, press `t` the next
day to listen again. You can also put your own in
`/var/lib/linedrive/subtitles/Show (Year)/S01E02.srt`, and need no account.

## Credits

Disc identities come from TheDiscDb's contributors (MIT). This product uses the
TMDB API but is not endorsed or certified by TMDB. OMDb's data is CC BY-NC 4.0.

Code is GPL-3.0-only; [`REUSE.toml`](REUSE.toml) and file headers have the rest.
