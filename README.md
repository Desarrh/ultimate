<div align="center">

### [⬇ Télécharger Ultimate](https://github.com/Desarrh/ultimate/releases/latest/download/Ultimate-setup.exe) · [⬇ Download Ultimate](https://github.com/Desarrh/ultimate/releases/latest/download/Ultimate-setup.exe)

Part of [Copper](https://github.com/Desarrh/copper), a set of small Windows apps · [Ultimate page with screenshots](https://github.com/Desarrh/copper/blob/main/docs/ultimate.md)

[Version portable / Portable version](https://github.com/Desarrh/ultimate/releases/latest/download/Ultimate-portable.exe) · Windows 10/11

<img src="assets/icon.png" width="112" alt="Ultimate">

# Ultimate

**One fast, beautiful library for all your PC games.**
Steam, Epic Games, GOG and any `.exe` — in one place.

[![Download](https://img.shields.io/github/v/release/Desarrh/ultimate?label=download&color=F5C84C)](https://github.com/Desarrh/ultimate/releases/latest)
[![CI](https://github.com/Desarrh/ultimate/actions/workflows/ci.yml/badge.svg)](https://github.com/Desarrh/ultimate/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0-7C5CFF)](LICENSE)
![Windows](https://img.shields.io/badge/platform-Windows%2010%2F11-5B9DFF)

<img src="docs/screenshots/library.png" alt="Library" width="860">

</div>

## Download

Get **[`Ultimate-setup.exe`](https://github.com/Desarrh/ultimate/releases/latest/download/Ultimate-setup.exe)** and run it. All files and checksums are on the [latest release](https://github.com/Desarrh/ultimate/releases/latest).
Updates install from inside the app in one click (signed packages).

## Features

- **Unified library** — installed and owned games from Steam, Epic Games and GOG, plus anything you add by `.exe` or shortcut.
- **Fuzzy search & command palette** — typos, initials ("bg3") and accents are fine, inline completion, Enter plays the first match; `Ctrl+K` opens a palette of games and commands.
- **What should I play?** — one click suggests a game you have never launched (or barely): *Play*, *Another one*, or *Not this one* (never suggested again, reversible). Installed games first, no repeats until all were seen, optional genre filter.
- **Free time** — tell it you have 30 minutes, an hour or an evening: it picks something that fits.
- **Play next** — an ordered queue with an estimated finish date for each game, at your own pace.
- **Statuses & views** — playing, finished, on hold, dropped, endless; *Backlog* and *Playing* views, plus your own saved filters.
- **One entry per game** — owned on several stores? Shown once, you choose the copy to start. Anything doubtful stays separate.
- **Recaps** — this month, this year, and a calendar of the last 365 days.
- **Run as admin** — games added by `.exe` start elevated by default (some need it), switchable per game; Ultimate itself never asks for admin rights.
- **Game mode (optional)** — with Lookout (a companion task manager, formerly Vigie) installed, frees RAM before you play and restores everything after, and offers to stop dev servers, Docker or WSL first.
- **Automatic collections** — Souls-like, Survival, Roguelite, Co-op… built from Steam user tags; add your own collections and favorites.
- **The colour follows the game** — the play button, bars and background take each game's dominant colour.
- **Achievements** — Steam and Epic, with rarity, unlock dates and a Steam-like list view when sorting by achievements.
- **Hall of Fame** — every game you finished at 100%, with its completion date.
- **Playtime everywhere** — Steam and Epic counters, plus Ultimate's own tracking for other games (even when launched outside the app). Survives a restart of Ultimate, ignores sleep.
- **Notes & ratings** — "where I'm at" notes per game, Letterboxd-style half-star ratings, favorites and reviews.
- **Time to beat** — HowLongToBeat story / extras / 100% durations next to your playtime.
- **News & patch notes** — official announcements only.
- **Free games & deals** — weekly freebies on Epic, Steam and GOG, discounts on your Steam wishlist, Windows notifications.
- **Steam friends** — who's online and what they play.
- **Save backups** — copies your save files after each game using the community [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest), ten versions kept, any of them put back in one click.
- **Right click** — play, status, queue, collections, hide, on any cover.
- **Your covers** — pick your own picture for any game.
- **Your data stays yours** — a dated copy every day, export and import in Settings, a damaged file repairs itself.
- **Stats** — totals, top games, genres, platforms, daily history and streak.
- **Light on resources** — closed to the tray or during a game, the window is freed and only the small Rust core stays; artwork resized to the displayed size and cached, virtualised grid.
- **English & French** — follows your Windows language, switchable in Settings (the installer too).
- Controller mode, system tray, start with Windows.

<img src="docs/screenshots/game-page.png" alt="Game page" width="860">
<p align="center"><sub>Game page: the colour follows the game, achievements, time to beat, rating, news</sub></p>

<table>
<tr>
<td><img src="docs/screenshots/list-view.png" alt="List view"></td>
<td><img src="docs/screenshots/hall-of-fame.png" alt="Hall of Fame"></td>
</tr>
<tr>
<td align="center">List view (sorted by achievements)</td>
<td align="center">Hall of Fame</td>
</tr>
</table>

## Command line

Other apps can drive Ultimate (it is told apart by the `UltimateCli` marker in the exe's version resource, value `play pick`):

| Command | Does |
|---|---|
| `Ultimate.exe --play <id>` | Runs a library game exactly like its *Play* button (game mode and time tracking included). If Ultimate already runs in the background, its window stays closed; otherwise it starts in the tray. Exit code **2**, nothing started, when the id is not in the library. Only library ids are accepted, never a path or a command. |
| `Ultimate.exe --pick` | Opens the window on *What should I play?* |

<p align="center"><img src="docs/screenshots/what-to-play.png" alt="What should I play?" width="760"></p>

## Language

Ultimate speaks **English and French**. It follows your Windows regional format, then your display language (English if neither is French) and you can switch any time in **Settings → Language**. Store texts (game names, achievements, free games) follow the same choice; new values show up at the next refresh.

## Connecting accounts (optional)

Everything installed is detected without any account. For more data, open **Settings**:

- **Steam** — paste a [Steam Web API key](https://steamcommunity.com/dev/apikey) (domain: `localhost`) and set *Game details* to public in your Steam privacy settings. Unlocks exact playtime, never-played games, achievements, friends and wishlist.
- **Epic Games** — sign in, then paste the `authorizationCode` shown by Epic. Unlocks Epic playtime and unlocked achievements.

Keys and tokens are stored in the **Windows Credential Manager**, never in plain files.

## Build from source

Requirements: Windows 10/11, [Rust](https://rustup.rs) (stable), [Node.js](https://nodejs.org) 20+, and the *Desktop development with C++* tools from Visual Studio Build Tools.

```bash
npm install
npm run tauri dev      # run with hot reload
npm run tauri build    # build the installer (src-tauri/target/release/bundle/nsis)
```

Tests:

```bash
npm test               # Rust unit tests
npm run audit          # checks the local library cache (duplicates, extras, missing data)
npm run test:ui        # end-to-end UI tests on a running app (see tests/ui.mjs)
```

## How it works

| Part | Where |
|---|---|
| Launcher detection (Steam VDF files, Epic manifests and catalog cache, GOG registry) | [`src-tauri/src/scan.rs`](src-tauri/src/scan.rs) |
| Metadata, artwork, colours, news, free games | [`src-tauri/src/meta.rs`](src-tauri/src/meta.rs), [`extra.rs`](src-tauri/src/extra.rs) |
| Accounts, achievements, Epic sign-in | [`src-tauri/src/accounts.rs`](src-tauri/src/accounts.rs) |
| Image resizing and cache (`img://` protocol) | [`src-tauri/src/img.rs`](src-tauri/src/img.rs) |
| Save backups | [`src-tauri/src/saves.rs`](src-tauri/src/saves.rs) |
| Interface | [`src/main.js`](src/main.js), [`src/style.css`](src/style.css), [`src/i18n.js`](src/i18n.js) |

Built with [Tauri 2](https://tauri.app). Games are launched through their own launcher (Steam, Epic) so DRM, overlays and cloud saves keep working.

## Disclaimer

Ultimate is an independent project, not affiliated with Valve, Epic Games, GOG, HowLongToBeat or any publisher. Game names, artwork and logos belong to their respective owners and are loaded from the stores at runtime.

## License

[GPL-3.0-or-later](LICENSE) © Desarrh
