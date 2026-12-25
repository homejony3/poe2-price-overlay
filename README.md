# PoE2 Price Overlay

A native Rust Windows overlay for **Path of Exile 2** that combines instant local pricing (`poe.ninja` + local ML/KNN trends) with official **PoE2 Trade2 API** buyout checks, side-by-side item comparison, loot session tracking, and zero G-Sync flicker.

## Features

- **Instant + live pricing:** Immediate `poe.ninja` exchange/unique floor and local GBDT/KNN estimate on hotkey press, refined against live Instant Buyout (`securable`) Trade2 comps.
- **Zero-429 rate limiting & caching:** Persistent multi-window GGG header rate limiter, disk-cached static data/leagues/searches, 0ms local pool filtering on checkbox changes, and 1-search-per-check budget.
- **Smart PoE 2 mod selection:** Live `poe.ninja` ladder ascendancy meta + empirical Trade2 price-lift weights, automatic Q20-normalized weapon DPS filtering (with read-only header DPS pill), unified hybrid affix rows, prefix/suffix tier marks (`P1`/`S2`), CraftingBase & Unidentified (Tier N) detection, and proper flask/charm decimal modifiers.
- **Side-by-side Item Compare & History:** Pop-out eye compare panel with paired modifier alignment, rune/socketable normalization, and recent price-check history.
- **G-Sync / VRR friendly & low RAM:** Uses `egui_software_backend` (CPU rasterizer via `softbuffer`), avoiding OpenGL/DXGI swapchain flicker and keeping PoE2 GPU headroom untouched.

## Requirements

- **Windows 10/11 (x64)**
- **Path of Exile 2** set to **Windowed Fullscreen** (borderless windowed)
- Optional: Microsoft Edge or Google Chrome for the interactive **GGG Login** button (higher account rate limits)

## Installation

Download either installer from the [Releases](https://github.com/homejony3/poe2-price-overlay/releases) page:

- `PoE2-Price-Overlay-*-Setup.exe` (NSIS per-user installer)
- `PoE2-Price-Overlay-*-x64.msi` (WiX per-user MSI installer)

> **Windows SmartScreen note:** Prebuilt installers are currently unsigned (code-signing certificates cost money). Windows Defender SmartScreen may show *"Windows protected your PC"*. You can click **More info → Run anyway**, verify the SHA256 hash on the release page, or build directly from source below.

## Hotkeys

| Hotkey | Action |
|---|---|
| `Alt+E` | Price-check the hovered item in PoE2 (or clipboard text outside the game) |
| `Alt+O` | Show / hide the overlay from the system tray |
| `Alt+K` | Toggle **Capture Mode** for the Loot Session tab (`Ctrl+Alt+C` on items in-game) |
| `Esc` | Hide the overlay to the system tray and return focus to PoE2 |

All hotkeys, league, filter percentages, and UI sizes can be customized in **Settings**.

## ToS Compliance & Privacy

- **ToS-safe input handling:** No memory reading, no packet sniffing, no DLL injection, no overlays drawn on top of game slots. One hotkey triggers one standard clipboard read (`Ctrl+Alt+C` / `Ctrl+C`).
- **No telemetry or third-party servers:** All requests go directly from your PC to `pathofexile.com`, `poe.ninja`, and (for item art) `poe2db.tw` / GGG CDN.
- **Optional `POESESSID` login:** The app works without signing in. If you choose **GGG Login** in Settings/top bar to raise Trade2 rate limits, an isolated Edge/Chrome window captures your `POESESSID` cookie over localhost CDP, stores it strictly in `%APPDATA%\poe2-price-overlay\config.json`, and sends it **only** to `pathofexile.com`.
- **Opt-in background collector:** Disabled by default on fresh installs. When enabled *and* signed in, it runs at most 1 Instant Buyout (`securable`) slice every 45s while idle and backs off automatically on rate limits.

## Build from Source

Requires Rust (stable, `x86_64-pc-windows-gnu` or `x86_64-pc-windows-msvc`):

```powershell
cargo test --workspace
cargo build --release -p poe2-price-overlay
```

The release executable is output to `target\release\poe2-price-overlay.exe`.

## Data Locations

Stored locally under `%APPDATA%\poe2-price-overlay\`:

- `config.json` — settings, hotkeys, league, and optional `POESESSID`
- `cache\` — Trade2 metadata (`stats.json`, `items.json`, `static.json`, `leagues.json`), `poe.ninja` prices + ladder meta, rate-limit state, and icon cache
- `data\` — locally collected buyout observations (`observations.jsonl`), `market_model.json`, and cleared-sales velocity snapshots

## License

MIT License — unofficial community tool, not affiliated with Grinding Gear Games.
