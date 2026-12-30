#!/usr/bin/env bash
# Makes the fixtures with several audio tracks from tests/fixtures/dialog.mp4 (needs ffmpeg):
#   two-tracks.mp4      track 1 "Anna lav" (eng): 0.5-3.5 s of the dialog; track 2 "Bob lav" (rus): 4-6 s of
#                       it, and the track itself starts 1 s into the file
#   two-tracks.mkv      the same in Matroska
#   silent-default.mp4  track 1 silent, track 2 very quiet noise, track 3 the dialog
#   silent-stereo-default.mp4  track 1 silent stereo, track 2 the dialog
#   dual-mono.m4a       one stereo track: left has sound in the first second only, right in the last only
set -euo pipefail
cd "$(dirname "$0")/../tests/fixtures"
F=(ffmpeg -hide_banner -loglevel error -y)
A=(-c:a aac -b:a 48k -ac 1 -ar 48000 -map_metadata -1 -fflags +bitexact -flags:a +bitexact)

W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT

"${F[@]}" -ss 0.5 -t 3 -i dialog.mp4 -map 0:a "${A[@]}" "$W/anna.m4a"
"${F[@]}" -ss 4 -t 2 -i dialog.mp4 -map 0:a "${A[@]}" "$W/bob.m4a"
"${F[@]}" -i "$W/anna.m4a" -itsoffset 1 -i "$W/bob.m4a" -map 0:a -map 1:a -c copy -fflags +bitexact \
  -metadata:s:a:0 title="Anna lav" -metadata:s:a:0 language=eng \
  -metadata:s:a:1 title="Bob lav" -metadata:s:a:1 language=rus \
  -disposition:a:0 default -disposition:a:1 0 two-tracks.mp4
"${F[@]}" -i two-tracks.mp4 -map 0 -c copy -fflags +bitexact \
  -metadata:s:a:0 title="Anna lav" -metadata:s:a:1 title="Bob lav" two-tracks.mkv
"${F[@]}" -f lavfi -t 3 -i anullsrc=r=48000:cl=mono -f lavfi -t 3 -i anoisesrc=r=48000:a=0.004:seed=1 \
  -i "$W/anna.m4a" -map 0:a -map 1:a -map 2:a "${A[@]}" \
  -disposition:a:0 default -disposition:a:1 0 -disposition:a:2 0 silent-default.mp4
"${F[@]}" -f lavfi -t 1 -i anullsrc=r=48000:cl=stereo -i "$W/bob.m4a" -map 0:a -map 1:a -c:a:0 aac -b:a:0 48k \
  -c:a:1 copy -map_metadata -1 -fflags +bitexact -flags:a +bitexact \
  -disposition:a:0 default -disposition:a:1 0 silent-stereo-default.mp4
"${F[@]}" -f lavfi -i "aevalsrc=if(lt(t\,1)\,0.3*sin(2*PI*440*t)\,0)|if(gt(t\,2)\,0.3*sin(2*PI*880*t)\,0):s=48000:d=3" \
  -c:a aac -b:a 64k -ac 2 -map_metadata -1 -fflags +bitexact -flags:a +bitexact dual-mono.m4a
ls -l two-tracks.mp4 two-tracks.mkv silent-default.mp4 silent-stereo-default.mp4 dual-mono.m4a
