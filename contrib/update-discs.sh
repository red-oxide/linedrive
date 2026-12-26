#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

# Rebuilds data/discs.tsv from TheDiscDb. Its repository is mostly cover art,
# so this only downloads the files that say what's on each disc.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git clone --quiet --depth 1 --filter=blob:none --no-checkout https://github.com/TheDiscDb/data "$work/discs"
git -C "$work/discs" sparse-checkout set --no-cone 'disc*.json' metadata.json
git -C "$work/discs" checkout --quiet

cargo run --quiet --release -p linedrived -- index "$work/discs" > "$work/discs.tsv"
# Something is wrong upstream, or here, if the list shrinks by much.
old=$(wc -l < data/discs.tsv)
new=$(wc -l < "$work/discs.tsv")
if ((new < old * 9 / 10)); then
    echo "the new index has $new lines, down from $old; not replacing it" >&2
    exit 1
fi
cp "$work/discs.tsv" data/discs.tsv
