# PoE2 Price Overlay

A native Rust Windows overlay app for **Path of Exile 2** that gives you an **instant local price estimate** the moment you press `Alt+E`, optionally refines it live against the official **PoE2 Trade2 API** (single-fetch fast path for Standard/Broad), minimizes cleanly to the **system tray**, and avoids G-Sync flicker completely.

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
| `Alt+E` | Price-check the hovered item in Path of Exile 2 (or current clipboard item outside the game). Shows an **instant local estimate** immediately, then refines live if enabled. |
| `Alt+O` | Show / hide the overlay window (Item / Session / Settings) from the system tray. |
| `Alt+K` | Toggle **Capture Mode** for the ToS-safe Loot Session. |
| `Esc` | Hide the overlay to the system tray and return focus to PoE2. |

All hotkeys can be customized in **Settings** (`config.json`, restart required to apply).

## Instant Local Market-Trend Pricing

When you press `Alt+E`, you see a price immediately (< 5 ms) — no waiting on HTTP round-trips:

1. **Stackables / currency / runes / essences / uncut gems:** instant lookup from cached **poe.ninja** rates (multiplied by stack size).
2. **Uniques:** instant lookup from the local unique price index built from previously fetched trade listings (`market_model.json`).
3. **Rare / Magic / Normal gear:** 3-layer local estimator combining:
   - **Layer A (Local k-NN):** similarity-weighted quantiles over previously fetched listings from the same league & item class (using each listing's real mod values + DPS/AR/EV/ES/iLvl).
   - **Layer B (Log-Price Ridge Regression):** per-class regularized regression over `ln(price_ex)` using the top 40 stats, weapon/armour totals, and base-type offsets — trained automatically in `< 1 ms` from `observations.jsonl` (capped at 4,000 recent listings).
   - **Layer C (Cold-Start PoE2 Priors):** heuristic baseline for high-value PoE2 stats (resistances, life, boots move speed, `+level of all skills`, Spirit, weapon DPS, ES, high iLvl bases) so even a fresh install gives an instant ballpark.
4. **Smart Auto-Refine & Speed Optimizations:**
   - **Smart skip:** when **Smart skip live query on confident local / vendor hits** is enabled, skips the ~5s live Trade2 round-trip whenever your local model has `High` confidence (or `Medium` vendor-trash confidence). Click **Live** anytime to force a live lookup.
   - **Background Market Trend Collector:** quietly fetches 1 slice (10 listings) every ~40s across 12 PoE2 categories + uniques (yielding immediately for 25s whenever you press `Alt+E`), and keeps TLS sockets warm via lightweight `HEAD` keep-alive.
   - **Parallel `/fetch` chunks:** Narrow searches (20–30 listings) fetch chunks concurrently to cut latency roughly in half.
   - **Top-4 Standard filters:** Standard mode keeps all matched mods editable but enables only the top 4 important ones by default, reducing 0-match fallbacks.
   - **Tighter clipboard polling:** `12ms` initial delay + `5ms` polling when copying from PoE2.
5. **Sync Market Trends:** click **Sync Market Trends** in **Settings** to seed the local trend DB immediately with recent online listings across Rings, Boots, Bows, Body Armours, and Uniques.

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

- **Standard** *(default)*: exact base type, top 4 non-junk non-fixed-implicit mods at **85%** (all matched mods remain editable), resistances/attributes collapsed to pseudo totals. Falls back to **Broad** automatically if 0 exact listings exist.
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
