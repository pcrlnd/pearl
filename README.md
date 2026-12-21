<p align="center"><img src="assets/icon-256.png" width="128" alt="pearl icon"></p>

# pearl

pcroland's encoding, audio and release lab toolkit.

Usage: `pearl COMMAND [ARGS]`, `pearl COMMAND -h` lists a command's options.

## Installation

Linux and macOS:

```sh
curl -fsSL https://pcro.land/pearl | sh
```

Windows (PowerShell):

```powershell
irm https://pcro.land/pearl.ps1 | iex
```

The binary goes to `~/.local/share/pearl/pearl` on Linux and macOS (the installer adds that folder to PATH in the shell's startup file) and to `%LOCALAPPDATA%\Programs\pearl\pearl.exe` on Windows (added to the user PATH).

## Commands

```
$ pearl
pearl 0.4.0

USAGE: pearl [-h] [-v] [-u] [-gc] [-c] COMMAND [ARGS ...]

FLAGS:
  -h, --help                show this help message.
  -v, --version             show the version.
  -u, --update              update pearl to the latest release.
  -gc, --generate-config    generate a config.toml next to pearl with every option, commented out
  -c, --config              show the config location and the current config

AUDIO:
  audiostretch              stretch audio between frame rates with sox
  downmix                   downmix to stereo with ffmpeg or Dolby coefficients
  towav                     decode audio to WAV or W64
  qaac                      encode audio to stereo AAC with qaac
  getdialnorm               show where the dialnorm of AC-3/E-AC-3 changes
  getchannels               show where the channels of AC-3/E-AC-3 change
  spectrogram               draw the spectrogram of audio files with sox
  spectrocomp               compare two audio tracks on a spectrogram image

VIDEO:
  createsample              cut a sample from a video
  dvdtomkv                  remux DVD titles to MKV with mkvmerge
  thumbnailgen              make a thumbnail sheet of a video
  imagegen                  save evenly spaced screenshots of a video
  changematrix              change the H.264 color matrix without re-encoding
  settitle                  set the title of MKV files
  chapterextract            extract chapters from MPLS playlists and videos
  dvmerge                   merge Dolby Vision and HDR10 video into one stream
  dvcrop                    remove the letterbox offsets from the Dolby Vision metadata

SUBTITLES:
  substoforced              make forced subtitles from full SRTs
  utf8toansi                convert UTF-8 text files to ANSI (Windows-1250)
  ansitoutf8                convert ANSI (Windows-1250) text files to UTF-8

NFO:
  nfocat                    print NFO files (CP437) in the terminal
  nfopng                    render an NFO file to PNG
  img2ansi                  convert images to block character art
  sfv                       make an SFV of the video files in a folder

DOWNLOAD:
  fastgrab                  download files over many connections

UPLOAD:
  keksh                     upload images to kek.sh
  buzzup                    upload files to buzzheavier
  compup                    upload comparison screenshots and print the BBCode

SYSTEM:
  wslremount                remount Windows drive letters under /mnt in WSL
  winuptime                 show how long Windows has been running (works in WSL)
  runat                     run a command at a given time
  myip                      show your public IP address and location
  isoextract                extract ISO images
  img2ico                   make an icon (.ico) from an image
  rename                    replace text in file names
  tooldownloader            download external tools next to pearl

run pearl COMMAND -h to see a command's options.
```

## Config

An optional `config.toml` file sets the defaults of the options, (next to the binary, on every OS)

`pearl -gc` generates a `config.toml` with every option commented out, `pearl -c` shows the location and the current config. Set `PEARL_CONFIG` to use another file.

One table per command, named like the command (`[downmix]`, `[substoforced]`). The keys are the long names of the options without the leading dashes: `normalize = -3`, `mode = "dolby"`, `char-size = "8x16"`. A flag is `true` to turn it on by default (`false` leaves it off). Repeatable options take an array of strings.

Precedence: command line > config > built-in default. `pearl COMMAND -h` shows the defaults that come from the config. Unknown tables, keys, wrong types and invalid choices are errors; values like times and numbers are checked by the command and the error says `(from config.toml)`.

Not configurable (per-run options): `--output` FILE of nfopng, thumbnailgen, createsample, changematrix and sfv, `--output` DIR of dvdtomkv, chapterextract and isoextract, `--force` of dvdtomkv, dvmerge, dvcrop, isoextract, fastgrab, wslremount and tooldownloader, `--list` of dvdtomkv and isoextract, `--title` of dvdtomkv and settitle, `--all` and `--dry-run` of rename, `--path` of tooldownloader, `--track1`, `--track2`, `--from-fps`, `--to-fps`, `--delay`, `--start`, `--end`, `--output` and `--force` of spectrocomp, `--reference`, `--folder` and `--delete` of substoforced, and `-h`. The `-o DIR` of utf8toansi, ansitoutf8 and imagegen can be set.

## External tools

Some commands need these tools. They are looked up in the `tools` folder next to the pearl binary first (every tool in its own subfolder), then on PATH.

| Command | Tools |
| --- | --- |
| audiostretch | ffmpeg, sox |
| downmix, towav, thumbnailgen, imagegen | ffmpeg, ffprobe |
| qaac | ffmpeg, ffprobe, qaac |
| getdialnorm, getchannels | ffmpeg, ffprobe (not for raw AC-3/E-AC-3 files) |
| spectrogram | ffmpeg, ffprobe, sox |
| spectrocomp | ffmpeg, ffprobe |
| createsample | mkvmerge, ffprobe (optional, checks the length) |
| dvdtomkv | mkvmerge |
| changematrix | ffmpeg, ffprobe, optionally mkvmerge, mkvextract, mkvpropedit |
| settitle | mkvpropedit |
| chapterextract | mkvmerge, mkvextract |
| dvmerge, dvcrop | dovi_tool, ffmpeg, ffprobe, mkvmerge |
| fastgrab | aria2c or curl |
| compup | oxipng with `--oxipng` |
| img2ico | magick (ImageMagick 7) |

`pearl tooldownloader all` downloads ffmpeg (with ffprobe), sox, qaac, [dovi_tool](https://github.com/quietvoid/dovi_tool) and [hdr10plus_tool](https://github.com/quietvoid/hdr10plus_tool) into those folders (`pearl tooldownloader ffmpeg` for just one, `-f` to download again even if up to date). Tools of 0.2.0 lying flat in `tools` are still found and are moved into the subfolders at the next run. `-p` also adds the folders to PATH. ffmpeg and ffprobe are GPL static builds (BtbN on Windows and Linux, martin-riedl.de on macOS): the latest stable one by default, `-b nightly` gets the newest git build (config: `[tooldownloader]` `ffmpeg-build = "nightly"`). sox is sox_ng, the maintained SoX fork, from the full builds of [pcrlnd/sox-builds](https://github.com/pcrlnd/sox-builds) and qaac is the latest release of [nu774/qaac](https://github.com/nu774/qaac). qaac is a Windows program, so it is only downloaded on Windows and in WSL (where `tools/qaac/qaac64.exe` runs through interop). Apple's CoreAudioToolbox DLLs (`tools/qaac/QTfiles64`) are not redistributable, so they are never bundled: pearl downloads Apple's iTunes installer on your machine (about 200 MB) and takes the DLLs out of it, the same files qaac's makeportable script copies.
