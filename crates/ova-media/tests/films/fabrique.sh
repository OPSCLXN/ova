#!/bin/sh
# Makes the files that the tests of playback read. Needs ffmpeg 7 with libx264, libvpx,
# libopus, libvorbis and libmp3lame. They are kept in the repository: this only has to be
# run again to change them.
#
# The films flash white for a tenth of a second at the beginning of each second, while
# their sound beeps: what is seen can be compared with what is heard.
set -e
cd "$(dirname "$0")"

ova() { ffmpeg -hide_banner -v error -y "$@"; }
same="-fflags +bitexact -flags:v +bitexact -flags:a +bitexact -map_metadata -1"
h264="-c:v libx264 -preset veryslow -crf 30 -pix_fmt yuv420p"
looks="color=c=0x204060:s=160x90:r=25:d=3,drawbox=x=0:y=0:w=80:h=45:color=0xC02020:t=fill,\
drawbox=enable=lt(mod(t\,1)\,0.1):color=white:t=fill"
beeps="aevalsrc=exprs='0.25*sin(2*PI*1000*t)*lt(mod(t,1),0.1)':s=48000:d=3"
flash() { ova -f lavfi -i "$looks" -f lavfi -i "$beeps" "$@"; }

# As most films are: pictures out of order, sound that begins with a run-up.
flash $same $h264 -bf 3 -g 25 -c:a aac -b:a 48k -movflags +faststart eclairs.mp4
# In pieces, as those that sites make.
flash $same $h264 -bf 2 -g 25 -c:a aac -b:a 48k -movflags +frag_keyframe+empty_moov+default_base_moof \
  morceaux.mp4
# Cut without being compressed again: what comes before 1.4 s is still in the file.
ova -ss 1.4 -i eclairs.mp4 -t 1.2 -c copy $same rogne.mp4
# Held upright.
ova -display_rotation 90 -i eclairs.mp4 -t 1 -c copy $same debout.mp4
# With codecs that are not read here.
flash $same -c:v libvpx-vp9 -crf 50 -b:v 0 -deadline good -c:a libopus -b:a 32k eclairs.webm

tones="aevalsrc=exprs='0.2*sin(2*PI*440*t)|0.2*sin(2*PI*660*t)':s=48000:d=2"
six="aevalsrc=exprs='0.2*sin(2*PI*300*t)|0.2*sin(2*PI*500*t)|0.2*sin(2*PI*700*t)|0.2*sin(2*PI*90*t)\
|0.2*sin(2*PI*1100*t)|0.2*sin(2*PI*1300*t)':channel_layout=5.1:s=48000:d=1"
said="-metadata title=Deux\ notes -metadata artist=Personne"
tone() { eval ova -f lavfi -i '"$tones"' $same "$said" "$@"; }
tone -ar 44100 -b:a 64k notes.mp3
tone -ar 44100 -b:a 64k notes.m4a
tone -c:a libvorbis -q:a 1 notes.ogg
tone -c:a libopus -b:a 32k notes.opus
tone -ar 22050 -c:a flac -t 0.4 notes.flac
tone -ar 8000 -c:a pcm_s16le -t 0.5 notes.wav
ova -f lavfi -i "$six" $same -ar 16000 -c:a flac -sample_fmt s16 -t 0.4 six-voies.flac
# With its cover.
cover="$(mktemp -d)/cover.png"
ova -f lavfi -i "color=0xE02020:s=32x32:d=0.04" $same -frames:v 1 "$cover"
eval ova -f lavfi -i '"$tones"' -i '"$cover"' -map 0 -map 1 $same "$said" -c:a libmp3lame -b:a 48k -t 1 \
  -c:v copy -disposition:v attached_pic pochette.mp3
ls -l
