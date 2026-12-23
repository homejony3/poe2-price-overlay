# PoE2 Price Overlay

A native Rust Windows overlay app for **Path of Exile 2** that gives you an **instant local price estimate** the moment you press `Alt+L`, optionally refines it live against the official **PoE2 Trade2 API** (single-fetch fast path for Standard/Broad), minimizes cleanly to the **system tray**, and avoids G-Sync flicker completely.

## Requirements & Setup

- **Windows 10/11** with Path of Exile 2 set to **Windowed Fullscreen** (borderless windowed).
- **G-Sync / VRR friendly:** uses `egui_software_backend` (CPU rasterizer + Win32 GDI `softbuffer`). There is **no OpenGL/DXGI swapchain**, so NVIDIA G-Sync won't flicker and PoE2 keeps 100% of your GPU.
- **No login / `POESESSID` required** — uses the public `poe.ninja` exchange API and the official `pathofexile.com/api/trade2` endpoints.
- All Rust tooling stays in `C:\toolsAI` (run `. C:\toolsAI\env.ps1` in any shell before building).

### Build, Test, Run

```powershell
powershell -ExecutionPolicy Bypass -File scripts\test.ps1
powershell -ExecutionPolicy Bypass -File scripts\build.ps1
powershell -ExecutionPolicy Bypass -File scripts\run.ps1
```

The release executable is written to `target\release\poe2-price-overlay.exe`.

## Hotkeys

| Hotkey | Action |
|---|---|
| `Alt+L` | Price-check the hovered item in Path of Exile 2 (or current clipboard item outside the game). Shows an **instant local estimate** immediately, then refines live if enabled. |
| `Alt+O` | Show / hide the overlay window (Item / Session / Settings) from the system tray. |
| `Alt+K` | Toggle **Capture Mode** for the ToS-safe Loot Session. |
| `Esc` | Hide the overlay to the system tray and return focus to PoE2. |

All hotkeys can be customized in **Settings** (`config.json`, restart required to apply).

## Instant Local Market-Trend Pricing

When you press `Alt+L`, you see a price immediately (< 5 ms) — no waiting on HTTP round-trips:

1. **Stackables / currency / runes / essences / uncut gems:** instant lookup from cached **poe.ninja** rates (multiplied by stack size).
2. **Uniques:** instant lookup from the local unique price index built from previously fetched trade listings (`market_model.json`).
3. **Rare / Magic / Normal gear:** 3-layer local estimator combining:
   - **Layer A (Local k-NN):** similarity-weighted quantiles over previously fetched listings from the same league & item class (using each listing's real mod values + DPS/AR/EV/ES/iLvl).
   - **Layer B (Learned Stat-Trend Model):** per-class/base median prices plus learned per-stat premiums built automatically from `observations.jsonl`.
   - **Layer C (Cold-Start PoE2 Priors):** heuristic baseline for high-value PoE2 stats (resistances, life, boots move speed, `+level of all skills`, Spirit, weapon DPS, ES, high iLvl bases) so even a fresh install gives an instant ballpark.
4. **Live Refinement (optional):** with **Auto-refine instant estimate with live Trade API** enabled in Settings, Standard and Broad queries fetch 10 listings in a single HTTP request and update the card live while saving every fetched listing's real stats back into your local trend DB. Turn it off for pure offline instant mode and use **Live Search** only when needed.
5. **Sync Market Trends:** click **Sync Market Trends** in **Settings** to seed the local trend DB with recent online listings across Rings, Boots, Bows, Body Armours, and Uniques (5 small rate-limited queries).

## System Tray

Clicking `—`, `✕`, pressing `Esc`, or losing focus hides the overlay cleanly to the Windows **system tray** (gold orb icon).

- **Left-click** the tray icon to toggle the overlay window.
- **Right-click** the tray icon for **Open Overlay**, **Settings**, **Toggle Capture Mode**, **Clear Session**, and **Quit**.

## Loot Session Workflow (ToS-Safe)

1. Turn **Capture Mode ON** (`Alt+K`, tray menu, or **Session** tab).
2. Hover items in-game and press `Ctrl+Alt+C` once per item (one keypress = one action).
3. Items appear immediately in **Session** with their instant local estimate, then refine sequentially in the background via the rate-limited Trade API.
4. Review totals, click **Narrow** on high-value items, or click **Export CSV**.

## Three Search Modes

- **Standard** *(default)*: exact base type, matched mods at **85%** (fixed-range implicits and junk mods excluded), resistances/attributes collapsed to pseudo totals. Falls back to **Broad** automatically if 0 exact listings exist.
- **Narrow**: exact base type, **all** matched mods at **90%**, quality/sockets/DPS/defences filters, up to `max_listings` fetched.
- **Broad**: item-class category instead of exact base, top 4 non-implicit mods at **70%** (`count` group with `min = n-1`).

## Data Locations

Stored under `%APPDATA%\poe2-price-overlay\`:

- `config.json` — league, hotkeys, filter percentages, thresholds, and preferences.
- `cache\stats.json`, `cache\items.json`, `cache\static.json` — Trade2 metadata (auto-refreshed every 24h).
- `cache\ninja_<league>.json` — `poe.ninja` exchange rates (auto-refreshed every 30m).
- `data\observations.jsonl` — locally logged trade listings (14-day retention) with each listing's actual stats.
- `data\market_model.json` — derived unique price index and per-class/stat trend model.
- `session_YYYYMMDD_HHMM.csv` — exported Loot Session snapshots.
