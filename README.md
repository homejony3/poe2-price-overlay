# PoE2 Price Overlay

A native Rust Windows overlay app for **Path of Exile 2** that reads hovered items on a hotkey (`Alt+L`), queries **poe.ninja** and the official **PoE2 Trade2 API**, applies robust anti-price-fixer statistics, minimizes cleanly to the **system tray**, and renders click-through **Inventory Price Badges** directly over checked items in your inventory grid.

## Requirements & Setup

- **Windows 10/11** with Path of Exile 2 set to **Windowed Fullscreen** (borderless windowed). Exclusive fullscreen hides always-on-top overlays.
- **G-Sync / VRR friendly:** uses `egui_software_backend` (CPU rasterizer + Win32 GDI `softbuffer`) for the overlay window and pure Win32 GDI layered graphics for the inventory badges HUD. There is **no OpenGL/DXGI swapchain**, so NVIDIA G-Sync won't flicker and PoE2 keeps 100% of your GPU.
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
| `Alt+L` | Price-check the hovered item in Path of Exile 2 (or current clipboard item when PoE2 isn't focused). Opens the overlay near the cursor and pins a badge if hovering an inventory slot. |
| `Alt+O` | Show / hide the main overlay window (Item / Session / Settings) from the system tray. |
| `Alt+K` | Toggle **Capture Mode** for the Loot Session & live inventory badges. |
| `Alt+I` | Toggle the click-through **Inventory Price Badges HUD** on/off. |
| `Esc` | Hide the overlay to the system tray and return focus to PoE2. |

All hotkeys can be customized in **Settings** (`config.json`, restart required to apply).

## System Tray

Clicking `—`, `✕`, pressing `Esc`, or losing focus hides the overlay cleanly to the Windows **system tray** (gold orb icon) without interrupting background pricing or inventory badges.

- **Left-click** the tray icon to toggle the overlay window.
- **Right-click** the tray icon for **Open Overlay**, **Settings**, **Toggle Capture Mode**, **Toggle Inventory Badges**, **Clear Inventory Badges**, and **Quit**.

## Inventory Price Badges HUD (ToS-Safe)

Path of Exile 2 does not log picked-up items to `Client.txt`, and reading game memory breaks GGG's Terms of Service. To stay 100% ToS-safe:

1. Turn **Capture Mode ON** (`Alt+K`, tray menu, or **Session** tab).
2. Open your inventory in PoE2, hover items, and press `Ctrl+Alt+C` once per item (one keypress = one action).
3. A click-through color-coded price pill appears directly over each checked inventory slot (even while the main window is hidden in the tray!):
   - **Green:** High value (`>= narrow_threshold_ex`, run a Narrow check!)
   - **Gold:** Worth listing
   - **Muted red:** Vendor / salvage
   - **Blue-gray:** Pricing (`...`) or uncertain (`?`)
4. **Calibration:** the default 12×5 inventory rectangle is auto-estimated from your primary monitor resolution. If badges look slightly shifted on your resolution or UI scale, open **Settings → Inventory Price Badges HUD**, enable **Show 12×5 calibration grid preview**, and click **Capture Top-Left (3s)** / **Capture Bottom-Right (3s)** while hovering the corners of your inventory grid (or adjust `L/T/W/H` directly).

## Three Search Modes

Every item check lets you switch modes or toggle/edit individual mod filters (`Min` / `Max`) and re-run **Search with my filters**:

1. **Standard** *(default first estimate)*: exact base type, matched explicit/implicit/fractured/desecrated mods at **85%** of your values (fixed-range implicits excluded), resistances and attributes collapsed into pseudo totals, and low-value "junk" mods excluded. Automatically falls back to **Broad** if 0 exact listings exist.
2. **Narrow**: exact base type, **all** matched mods (including junk and implicits) at **90%**, item level filter for Normal/Magic bases (`ilvl - 2`), quality (`>= 10%`), rune sockets, and weapon pDPS/eDPS/DPS or armour AR/EV/ES at **90%**.
3. **Broad**: searches by **item-class category** (e.g. `weapon.bow`, `accessory.ring`) instead of exact base, using the **top 4 important non-implicit mods** at **70%** in a `count (min = n-1)` group.

Stackable currency, fragments, runes, essences, soul cores, idols, omens, catalysts, distilled emotions, breach/abyss items, and uncut gems are priced **instantly** from **poe.ninja** (multiplied by stack size).

## Better Price Predictions

Before estimating, listings go through:

1. Drop unpriced or unconvertible listings.
2. **Seller deduplication**: keep only each account's cheapest listing.
3. **Anti-bait filter**: compute the median `m` of the cheapest 10 sellers and drop suspicious listings below `0.35 * m`.
4. **Recency weighting**: `< 24h` = `1.0`, `< 3d` = `0.7`, older = `0.4`.
5. **Weighted quantiles**: **Quick-sell** (`q15`), **List price** (`q30`), **High end** (`q75`).
6. **Confidence badge**: `High`, `Medium`, `Low`, or `None`.
7. **Local k-NN model**: fetched trade listings are logged to `observations.jsonl`; once `>= 8` similar items (similarity `>= 0.6`, same class & league, last 7 days) exist, a secondary **Model estimate** line is shown.

## Data Locations

All runtime data is stored under `%APPDATA%\poe2-price-overlay\`:

- `config.json` — league, hotkeys, filter percentages, thresholds, HUD calibration, and preferences.
- `cache\stats.json`, `cache\items.json`, `cache\static.json` — Trade2 metadata (auto-refreshed every 24h).
- `cache\ninja_<league>.json` — `poe.ninja` exchange rates (auto-refreshed every 30m).
- `data\observations.jsonl` — locally logged trade listings used by the k-NN predictor.
- `session_YYYYMMDD_HHMM.csv` — exported Loot Session snapshots.

## Roadmap

- Tier-aware Broad search using `mods.json` tier tables from the companion crafting project.
- Historical exchange-rate sparklines and trend alerts.
- Richer local k-NN feature weighting (base type, ilvl, weapon DPS, armour values).
- Optional official OAuth stash-tab reading once GGG exposes PoE2 stash endpoints.
