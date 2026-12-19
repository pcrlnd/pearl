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

**AUDIO**

| Command | Description |
| --- | --- |
| audiostretch | stretch audio between frame rates with sox |
| downmix | downmix to stereo with ffmpeg or Dolby coefficients |
| towav | decode audio to WAV or W64 |
| qaac | encode audio to stereo AAC with qaac |
| getdialnorm | show where the dialnorm of AC-3/E-AC-3 changes |
| getchannels | show where the channels of AC-3/E-AC-3 change |
| spectrogram | draw the spectrogram of audio files with sox |

**VIDEO**

| Command | Description |
| --- | --- |
| createsample | cut a sample from a video |
| thumbnailgen | make a thumbnail sheet of a video |
| imagegen | save evenly spaced screenshots of a video |
| changematrix | change the color matrix of H.264 video without re-encoding |
| settitle | set the title of MKV files |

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

**DOWNLOAD**

| Command | Description |
| --- | --- |
| fastgrab | download files over many connections |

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
| runat | run a command at a given time |
| myip | show your public IP address and location |
| isoextract | extract ISO images |
| img2ico | make an icon (.ico) from an image with ImageMagick |
| rename | replace text in file names |
| tooldownloader | download ffmpeg, sox and qaac next to pearl |

## Config

An optional TOML file sets the defaults of the options.

`config.toml` lives next to the binary, on every OS:

| OS | Location |
| --- | --- |
| Linux, macOS | `~/.local/share/pearl/config.toml` |
| Windows | `%LOCALAPPDATA%\Programs\pearl\config.toml` |

`pearl -gc` generates a `config.toml` with every option commented out, `pearl -c` shows the location and the current config. Set `PEARL_CONFIG` to use another file.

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

`pearl tooldownloader all` downloads ffmpeg (with ffprobe), sox and qaac into that folder (`pearl tooldownloader ffmpeg` for just one, `-f` to download again even if up to date). ffmpeg and ffprobe are the latest stable GPL static builds (BtbN on Windows and Linux, martin-riedl.de on macOS), sox is sox_ng, the maintained SoX fork, from the full builds of [pcrlnd/sox-builds](https://github.com/pcrlnd/sox-builds) and qaac is the latest release of [nu774/qaac](https://github.com/nu774/qaac). qaac is a Windows program, so it is only downloaded on Windows and in WSL (where `tools/qaac64.exe` runs through interop). Apple's CoreAudioToolbox DLLs (`tools/QTfiles64`) are not redistributable, so they are never bundled: pearl downloads Apple's iTunes installer on your machine (about 200 MB) and takes the DLLs out of it, the same files qaac's makeportable script copies.
