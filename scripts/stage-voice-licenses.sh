#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail
destination=${1:?Pass the candidate license directory}
mkdir -p "$destination"
scratch=$(mktemp -d)
trap 'rm -f "$scratch/espeak.zip" "$scratch/piper.zip"; rmdir "$scratch"' EXIT

archive() {
  local file=$1 url=$2 sha=$3
  curl --fail --silent --show-error --location --max-time 90 "$url" --output "$scratch/$file"
  local actual
  if command -v sha256sum >/dev/null; then
    actual=$(sha256sum "$scratch/$file")
  else
    actual=$(shasum -a 256 "$scratch/$file")
  fi
  test "${actual%% *}" = "$sha"
}
espeak=ed530aa113046142eb5115cf2fc9157854d0ffe1
piper=f3ff95afc03640bc1399e113e83361192a2fafb4
archive espeak.zip "https://codeload.github.com/csukuangfj/espeak-ng/zip/$espeak" e4e262cbe34f7fe21f91f1ba3397f2728e1f30eafbae7853f2b753a9ed13f0dd
archive piper.zip "https://codeload.github.com/csukuangfj/piper-phonemize/zip/$piper" d9cca4e2bdc7d6dd8dffb96a4668283dbd3f77a9c194a3e530c1e8eba9406a5d
unzip -p "$scratch/espeak.zip" "espeak-ng-$espeak/COPYING" > "$destination/eSpeak-NG-GPL-3.0.txt"
unzip -p "$scratch/espeak.zip" "espeak-ng-$espeak/COPYING.APACHE" > "$destination/eSpeak-NG-Apache.txt"
unzip -p "$scratch/espeak.zip" "espeak-ng-$espeak/COPYING.BSD2" > "$destination/eSpeak-NG-BSD-2-Clause.txt"
unzip -p "$scratch/espeak.zip" "espeak-ng-$espeak/COPYING.UCD" > "$destination/eSpeak-NG-UCD.txt"
unzip -p "$scratch/piper.zip" "piper-phonemize-$piper/LICENSE.md" > "$destination/Piper-Phonemize.txt"
