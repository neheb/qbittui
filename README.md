# qbittui

A terminal UI for qBittorrent, talking to its WebUI API (works with qBittorrent 4.x and 5.x).

## Install

Static Linux binaries for amd64, arm64, armv7 and armv6, and a Windows x86_64 build, are attached to each
[GitHub release](https://github.com/neheb/qbittui/releases). Or build from source with `cargo install --path .`.

## Usage

Enable the WebUI in qBittorrent (Tools → Options → Web UI), then:

```sh
qbittui --url http://localhost:8080
```

It asks for the username and password, unless qBittorrent is set to let this machine in without. Nothing is
saved. To not be asked, set `QBT_USERNAME` and `QBT_PASSWORD`, or put them in the config file below, where
`password_command` can fetch the password from a password manager. Without a terminal it never asks.

There are flags for these too (`-U`, `-P`), but other users of this machine can see a password given with `-P` in
the process list. `QBT_URL` works as well. `--interval` sets the refresh rate (seconds, default 2).

## Config file

Settings can also live in `~/.config/qbittui/config.toml` (respects `$XDG_CONFIG_HOME`; on Windows
`%APPDATA%\qbittui\config.toml`; use `--config` or `QBITTUI_CONFIG` for another path). Flags and environment
variables take precedence over it. Every key is optional:

```toml
url = "http://localhost:8080"
username = "admin"
password = "secret"                          # or, to keep it out of the file:
password_command = "pass show qbittorrent"   # first line this shell command (cmd on Windows) prints
interval = 2                                 # refresh, seconds
torrent_dir = "~/Downloads/"                 # where the add dialog starts
mouse = true
ca_cert = "~/.config/qbittui/webui.pem"     # trust this certificate (see HTTPS below)
insecure = false                             # true skips certificate checks entirely

[path_map]                                   # server directory = where it is on this machine
"/downloads" = "/mnt/nas/downloads"
```

Unknown keys are reported as errors, so typos don't go unnoticed.

## Opening files

`enter` on a file in a torrent's file list opens it with the default application (`xdg-open`, `open` on macOS,
Explorer on Windows). qBittorrent reports paths as it sees them, so if it runs in a container or on another
machine, `[path_map]` says where its directories are mounted here. Above, a file the server has in
`/downloads/tv` is opened from `/mnt/nas/downloads/tv`. Add a line per mount; the most specific one applies, `~`
is expanded in the local directory, and paths that match none are used unchanged. As a TOML table, it has to
come after all the plain keys.

Video, audio, images, subtitles and plain text open right away; anything else might be a program and asks for a
`y` first. On Windows, network paths (`\\host\share`) are used only if they come from `[path_map]`.

## HTTPS

With an `http://` URL the password crosses the network unencrypted, which is fine on this machine or a network
you trust. Redirects are not followed, so give the final address.

Certificates are checked against the system's trusted roots. For qBittorrent's WebUI with a self-signed
certificate, point `ca_cert` (or `--ca-cert`, `QBT_CA_CERT`) at that certificate in PEM form, the same file
configured under Tools → Options → Web UI. The server must present exactly that certificate, or one signed by
it if it's your own CA, so the connection stays verified.

`insecure = true` (or `--insecure`) accepts any certificate. Anyone able to intercept the connection could then
read the WebUI password, so prefer `ca_cert`.

## Adding torrents

`a` opens a form with three fields:

- **Source**: starts in `~/Downloads/` (`--torrent-dir` / `QBT_TORRENT_DIR` to change). Tab completes
  directories and `.torrent` files like a shell: the first Tab fills the common prefix, further Tabs cycle
  through matches, → accepts the current match. Pasting a magnet link or URL replaces the prefilled directory.
- **Category**: ←/→ to cycle; preselected from the sidebar.
- **Save path**: shows, greyed out, where qBittorrent will put the torrent: its default save path, or the
  category's path when Automatic Torrent Management is on. That path isn't sent, so qBittorrent's own logic
  applies. Type a path to override it (`~` is expanded on this machine), or press → to copy the shown path in
  and edit it.

## Keys

| Key | Action |
| --- | --- |
| `j`/`k` | next / previous category |
| `J`/`K` | next / previous tag |
| ↑/↓, PgUp/PgDn, Home/End | move in the torrent list |
| `enter` | show the selected torrent's files: ↑/↓ or `j`/`k` move, `g`/`G` top/end, `space` download/skip, `+`/`-` priority, `enter` open file / fold folder, ←/esc back |
| ←/→, `tab`, `1`-`6` | state filter: all / downloading / seeding / paused / active / errored |
| `space` | mark torrent (actions apply to all marked) |
| `p` | pause / resume |
| `d` | delete (`y` keep data, `D` delete data) |
| `C` | set category of the torrent(s); type to filter, or type a new name to create it |
| `T` | tag / untag the torrent(s): a checklist of tags, toggles apply immediately; type a new name to create one |
| `c` / `R` | force recheck / reannounce |
| `a` | add a torrent (see above) |
| `/` | search by name |
| `s` / `S` | cycle sort column / reverse |
| `r` | refresh now |
| `?` | help |
| `q` | quit |

## Mouse

Click a category, tag, filter tab, or torrent to select it; right-click a torrent to mark it; the wheel scrolls
whichever pane it is over. Mouse capture disables the terminal's own text selection (most terminals bypass it
with Shift+drag); run with `--no-mouse` to turn it off.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

## Credits

The Windows icon is the [qBittorrent](https://github.com/qbittorrent/qBittorrent) logo with a terminal added. The
logo is by HVS and Atif Afzal, licensed GPL-2.0-or-later. qbittui is a separate project, not affiliated with
qBittorrent.
