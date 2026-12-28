<!--
SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
SPDX-License-Identifier: GPL-3.0-only
-->

# Changelog

All notable changes to linedrive. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions are
[calendar versions](https://calver.org/), `YY.MINOR.PATCH`.

## [26.0.0] - Unreleased

### Added

- `linedrived`, which scans, rips, encodes and files DVDs, Blu-rays and 4K
  Blu-rays, once approved.
- `linedrive`, a terminal interface and commands for it.
- An index of known discs from TheDiscDb.
- Templates for how movies, episodes and extras are named, and
  `linedrived check` to try them.
- Rips and encodes are written to the disk itself before they count as done, and
  one that's since been damaged is made again.
- Looking discs up on OMDb instead of TMDb, and `{imdb}` in names.
- Listening to episodes whose numbers are guesses, and comparing them with
  subtitles before filing (`listen`). `linedrive listen`, or `t`, does it again.
- `linedrive skip`, or `space`, to go on without a title that failed. A retry
  brings it back.
- `linedrive retry --rip`, or `R`, to start what failed over from the disc.
- `services.linedrive` for NixOS, and HandBrake with Intel QSV.
