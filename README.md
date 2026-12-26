# PoE2 Price Overlay

A native Rust Windows overlay for **Path of Exile 2** that combines instant local pricing (`poe.ninja` + local ML/KNN trends) with official **PoE2 Trade2 API** buyout checks, side-by-side item comparison, loot session tracking, and a CPU-rendered interface.

## Features

- **Instant + live pricing:** Immediate `poe.ninja` exchange/unique floor and local GBDT/KNN estimate on hotkey press, refined against live Instant Buyout (`securable`) Trade2 comps.
- **Rate limiting and caching.** The app tracks GGG rate-limit headers, caches Trade2 data and queries, and can reapply filters to already-fetched listings. Interactive checks can run an additional, rate-limited fallback search when the market is thin. Servers can still return HTTP 429.
- **Smart PoE 2 mod selection:** Slot and build-aware filters, bounded signals from independent Trade2 asks, optional locally imported equipped-item samples, automatic Q20-normalized weapon DPS filtering, unified hybrid affix rows, prefix/suffix tier marks (`P1`/`S2`), CraftingBase & Unidentified (Tier N) detection, and flask/charm decimal modifiers.
- **Side-by-side Item Compare & History:** Pop-out eye compare panel with paired modifier alignment, rune/socketable normalization, and recent price-check history.
- **CPU-rendered overlay.** The interface uses `egui_software_backend` and `softbuffer`. G-Sync and other variable refresh behavior depend on the display and driver settings.

## Requirements

- **Windows 10/11 (x64)**
- **Path of Exile 2** set to **Windowed Fullscreen** (borderless windowed)
- Optional: Microsoft Edge or Google Chrome for the interactive **GGG Login** button (higher account rate limits)

## Installation

Download either installer from the [Releases](https://github.com/homejony3/poe2-price-overlay/releases) page:

- `PoE2-Price-Overlay-*-Setup.exe` (NSIS per-user installer)
- `PoE2-Price-Overlay-*-x64.msi` (WiX per-user MSI installer)

> The installers are unsigned, so Windows SmartScreen may prompt you. For v0.1.11, use the accompanying `PoE2-Price-Overlay-0.1.11-SHA256SUMS.txt`. Compare the installer hash using `Get-FileHash -Algorithm SHA256 <installer>` before running it. Close the overlay before upgrading and use the same installer format as your existing installation.

## Hotkeys

| Hotkey | Action |
|---|---|
| `Alt+E` | Price-check the hovered item in PoE2 (or clipboard text outside the game) |
| `Alt+O` | Show / hide the overlay from the system tray |
| `Alt+K` | Toggle **Capture Mode** for the Loot Session tab (`Ctrl+Alt+C` on items in-game) |
| `Esc` | Hide the overlay to the system tray and return focus to PoE2 |

All hotkeys, league, filter percentages, and UI sizes can be customized in **Settings**.

## Input, network and privacy

- In PoE2, the price-check hotkey sends `Ctrl+Alt+C` and waits for the clipboard to change. If it does not change, the overlay tries `Ctrl+C`. Outside the game it reads existing clipboard text. The optional clipboard restore setting restores prior text after a game price check.
- Capture Mode polls for clipboard changes and queues detected PoE2 items for pricing. Turn Capture Mode off when you finish recording a loot session.
- The overlay uses GGG Trade2 for listing and trade metadata, poe.ninja for economy prices, and poe2db.tw and GGG's CDN for item artwork. It stores market listing observations locally for pricing and model updates.
- GGG sign-in is optional. **GGG Login** opens Edge or Chrome with a dedicated browser profile and reads the `POESESSID` cookie through the browser's localhost debugging interface. The app uses a temporary profile for each login and attempts to remove it when the login window closes. A crash or locked files can leave browser data behind. The overlay stores its own session copy in `config.json` using Windows DPAPI for the current Windows user, and attaches it to GGG requests. Use the overlay's sign-out control to remove the saved session and clean up the legacy browser profile.
- The background collector is off by default. When enabled with a saved session, it schedules one Instant Buyout market slice per 45-second interval while idle and backs off on rate limits.

## Build from Source

Use stable Rust for the `x86_64-pc-windows-gnu` target with MinGW-w64 `gcc`, `ar`, and `windres` on your `PATH`. The current portable development setup provides these tools through `C:\toolsAI\env.ps1`.

```powershell
cargo test --workspace --locked
cargo build --release --workspace --locked --target-dir target
```

The build produces `target\release\poe2-price-overlay.exe`. To package the Windows release with the portable development setup, run the following from the project root.

```powershell
. C:\toolsAI\env.ps1
.\scripts\package.ps1
```

The package script rebuilds the locked release, builds the NSIS and WiX 3 installers, then writes both installers and their versioned SHA-256 checksum file in `dist\`. The version comes from Cargo. The defaults use tools under `C:\toolsAI`. Use `-MakeNsis` and `-WixBin` to point to other installations of NSIS and WiX 3 with their license files present. Packaging also uses the license texts included with the Rust `rust-docs` component.

## Data Locations

Stored locally under `%APPDATA%\poe2-price-overlay\`:

- `config.json` — settings, hotkeys, league, and an optional Windows DPAPI-protected session
- `auth-profiles\` — temporary Edge or Chrome profile directories used for interactive sign-in
- `cache\` — Trade2 metadata (`stats.json`, `items.json`, `static.json`, `leagues.json`), `poe.ninja` economy prices, rate-limit state, icon cache, optional equipped-item samples, and `trade_cache.json` with cached Trade2 listings that can include seller account names
- `data\` — locally collected buyout observations (`observations.jsonl`), `market_model.json`, cleared-sales velocity snapshots, and `active_listings.json`, which can include seller account names from Trade2

## Import Equipped Item Samples

Save a JSON file at `%APPDATA%\poe2-price-overlay\cache\equipped_samples.json`. Use the exact league name selected in the overlay, the collection time in UTC, and copied item text from real equipped rare items. Omit account and character names. The file stays local.

```json
{
  "league": "Your exact league name",
  "sampled_at": "2026-12-25T18:00:00Z",
  "items": [
    "Item Class: Rings\nRarity: Rare\nSample\nRuby Ring\n--------\nItem Level: 80\n--------\n+110 to maximum Life"
  ]
}
```

Replace the example timestamp and entries with your own samples. Each slot needs at least **eight distinct rare items** collected within the last **seven days** to affect filter ranking. Use **Settings → Equipped item samples → Reload equipped samples** after saving. The overlay uses local samples for equipment usage and poe.ninja for economy prices.

## License

Original project code and documentation are available under the [MIT License](LICENSE). See [third-party notices](THIRD-PARTY-NOTICES.md) for fonts, artwork, and test data. This unofficial community tool has no affiliation with Grinding Gear Games.
