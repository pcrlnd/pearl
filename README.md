<p align="center"><img src="assets/icon-256.png" width="128" alt="pearl icon"></p>

# pearl

pcroland's encoding, audio and release lab toolkit.

Usage: `pearl COMMAND [ARGS]`, `pearl COMMAND -h` lists a command's options.

## Installation

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/pcrlnd/pearl/main/install/install | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/pcrlnd/pearl/main/install/install.ps1 | iex
```

The binary goes to `~/.local/share/pearl/pearl` on Linux and macOS (the installer adds that folder to PATH in the shell's startup file) and to `%LOCALAPPDATA%\Programs\pearl\pearl.exe` on Windows (added to the user PATH). Set `PEARL_INSTALL_DIR` to install elsewhere.

## Commands

**AUDIO**

| Command | Description |
| --- | --- |
| audiostretch | stretch audio between frame rates with sox |
| downmix | downmix to stereo with ffmpeg or Dolby coefficients |
| qaac | encode audio to stereo AAC with qaac |
| getdialnorm | show where the dialnorm of AC-3/E-AC-3 changes |
| getchannels | show where the channels of AC-3/E-AC-3 change |

**VIDEO**

| Command | Description |
| --- | --- |
| createsample | cut a sample from a video |
| thumbnailgen | make a thumbnail sheet of a video |
| imagegen | save evenly spaced screenshots of a video |
| changematrix | change the color matrix of H.264 video without re-encoding |

**SUBTITLES**

| Command | Description |
| --- | --- |
| substoforced | make forced subtitles from full SRTs |
| utf8toansi | convert UTF-8 text files to ANSI (Windows-1250) |
| ansitoutf8 | convert ANSI (Windows-1250) text files to UTF-8 |

**NFO**

| Command | Description |
| --- | --- |
| nfocat | print NFO files (CP437) in the terminal |
| nfopng | render an NFO file to PNG |
| img2ansi | convert images to block character art |
| sfv | make an SFV of the video files in a folder |

**UPLOAD**

| Command | Description |
| --- | --- |
| keksh | upload images to kek.sh |
| buzzup | upload files to buzzheavier |
| compup | upload comparison screenshots and print the BBCode |

**SYSTEM**

| Command | Description |
| --- | --- |
| wslremount | remount Windows drive letters under /mnt in WSL |
| winuptime | show how long Windows has been running (works in WSL) |
| tooldownloader | download ffmpeg, sox and qaac64 next to pearl |

## substoforced

`substoforced` makes forced subtitles from full SRTs. A cue is kept if any enabled selector matches it: `-r` forced subtitles (`.srt` or PGS `.sup`) whose cues it overlaps, `-f` SubsMask2Img images whose timecodes it overlaps, `-k` heuristic rules (`upper`, `music`, `italic`, `top`; all four by default, `none` when `-r` or `-f` is given). `-mo` sets the minimum overlap in ms (default 1).

```sh
pearl substoforced full.srt
pearl substoforced -r eng_forced.sup hun_full.srt
pearl substoforced -r forced1.srt -r forced2.sup -k upper full.srt
pearl substoforced -f masks/ full.srt
```

## compup

`compup` uploads comparison screenshots and prints the BBCode to stdout. Without inputs it uses `*.png` of the current directory. `-s ncore` (default) and `-s bithumen` upload the images and their thumbnails to kek.sh, `-s ptp` uploads the images to ptpimg.me and needs an API key (`api-key` under `[compup]` in the config, or `-k`). `-o` runs oxipng on the images first (in place).

```sh
pearl compup -s ptp -c "source, encode" *.png
pearl compup -c "source, encode" -n 2 -w 600
```

```toml
[compup]
api-key = "your-ptpimg-api-key"
```

## sfv

`sfv` makes an SFV of the video files directly in a folder (CRC-32, sorted by name) and writes it inside the folder, or to `-o` with a single folder. The default name is:

- the video's name with `.sfv` when the folder has one video
- the first video's name without its `E01` marker when there are several (`Show.S01E01.1080p-GRP.mkv` gives `Show.S01.1080p-GRP.sfv`)
- the folder name when the first video has no `E01`

```sh
pearl sfv Release.Name.1080p.WEB-DL-GRP/
```

## changematrix

`changematrix` rewrites the color matrix in the H.264 stream (the VUI `matrix_coefficients`) with ffmpeg's `h264_metadata` filter, without re-encoding. It takes raw `.h264`/`.264`/`.avc` streams or `.mkv` files; an MKV is remuxed with everything kept (tracks, flags, chapters, attachments, tags) and its container color values are updated to match. `-m, --matrix` defaults to `bt709`; `-p, --primaries` and `-t, --transfer` default to `unspecified`, which is what x264 writes when only `--colormatrix` is set. Any of the three can be `keep`, which leaves that value as it is in the input (stream and MKV container); all three `keep` is an error. `-mm` remuxes MKVs with mkvmerge instead of ffmpeg: the H.264 tracks are extracted with mkvextract (with their timestamps), fixed, and muxed back into a copy of the original with their properties and track positions kept, so everything else stays as mkvmerge wrote it. The output is `<name>_<matrix>.<ext>` in the current directory, or `<name>_color.<ext>` with `-m keep`, or `-o` with a single input.

```sh
pearl changematrix movie.mkv
pearl changematrix -m bt470bg stream.h264
pearl changematrix -m keep -p bt709 -t keep movie.mkv
```

## Config

An optional TOML file sets the defaults of the options.

`config.toml` lives next to the binary, on every OS:

| OS | Location |
| --- | --- |
| Linux, macOS | `~/.local/share/pearl/config.toml` |
| Windows | `%LOCALAPPDATA%\Programs\pearl\config.toml` |

`pearl -gc` generates a `config.toml` with every option commented out (it asks before overwriting an existing one), `pearl -c` shows the location and the current config. Set `PEARL_CONFIG` to use another file. The file is never created automatically, a missing file is fine, and installs and `pearl -u` never touch it.

One table per command, named like the command (`[downmix]`, `[substoforced]`). The keys are the long names of the options without the leading dashes: `normalize = -3`, `mode = "dolby"`, `char-size = "8x16"`. A flag is `true` to turn it on by default (`false` leaves it off). Repeatable options take an array of strings.

Precedence: command line > config > built-in default. `pearl COMMAND -h` shows the defaults that come from the config. Unknown tables, keys, wrong types and invalid choices are errors; values like times and numbers are checked by the command and the error says `(from config.toml)`.

Not configurable (per-run options): `--output` FILE of nfopng, thumbnailgen and createsample, substoforced `--reference`, `--folder` and `--delete`, wslremount `--force`, and `-h`. The `-o DIR` of utf8toansi, ansitoutf8 and imagegen can be set.

```toml
[downmix]
mode = "ffmpeg"
normalize = -1

[createsample]
start = "10:00"
length = 60

[img2ansi]
dither = true
```

## External tools

Some commands need these tools. They are looked up in the `tools` folder next to the pearl binary first, then on PATH.

`pearl tooldownloader all` downloads ffmpeg (with ffprobe), sox and qaac64 into that folder (`pearl tooldownloader ffmpeg` for just one, `-f` to download again even if up to date). ffmpeg and ffprobe are the latest stable GPL static builds (BtbN on Windows and Linux, martin-riedl.de on macOS), sox is from [pcrlnd/sox-builds](https://github.com/pcrlnd/sox-builds) and qaac64 is the latest release of [nu774/qaac](https://github.com/nu774/qaac). qaac64 is a Windows program, so it is only downloaded on Windows and in WSL (where `tools/qaac64.exe` runs through interop). Apple's CoreAudioToolbox DLLs (`tools/QTfiles64`) are not redistributable, so they are never bundled: pearl downloads Apple's iTunes installer on your machine (about 200 MB) and takes the DLLs out of it, the same files qaac's makeportable script copies.

What uses what:

- ffmpeg: audiostretch, downmix, qaac, thumbnailgen, imagegen, changematrix, and getdialnorm / getchannels (only for inputs that aren't raw .ac3/.eac3 files)
- ffprobe: downmix, thumbnailgen, imagegen, changematrix, getdialnorm / getchannels (only for inputs that aren't raw .ac3/.eac3 files), createsample (optional, for the length check)
- qaac64: qaac (a Windows program, `qaac64.exe` is found from WSL too)
- oxipng: compup (only with `-o`)
- sox: audiostretch
- mkvmerge: createsample, changematrix (optional, to check the container's color values; required with `-mm`)
- mkvextract: changematrix (only with `-mm`)
- mkvpropedit: changematrix (optional, to fix the container's color values if ffmpeg leaves them wrong)
- WSL and sudo: wslremount
- WSL interop (`powershell.exe`) when used from WSL: winuptime

## Fonts

The fonts used by nfopng are in `assets/nfopng`, see `assets/nfopng/LICENSE.md` for their licenses.
