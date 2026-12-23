# PoE2 Price Overlay

A native Rust Windows overlay app for **Path of Exile 2** that reads hovered items on a hotkey (`Alt+L`), queries **poe.ninja** and the official **PoE2 Trade2 API**, applies robust anti-price-fixer statistics, and tracks a **Loot Session** for pricing an inventory run without breaking GGG's Terms of Service.

## Requirements & Setup

- **Windows 10/11** with Path of Exile 2 set to **Windowed Fullscreen** (borderless windowed). Exclusive fullscreen hides always-on-top overlays.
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
| `Alt+L` | Price-check the hovered item in Path of Exile 2 (or current clipboard item when PoE2 isn't focused). Opens the overlay near the cursor. |
| `Alt+K` | Toggle **Capture Mode** for the Loot Session. |
| `Esc` | Hide the overlay and return focus to Path of Exile 2. |

Hotkeys can be customized in **Settings** (`config.json`, restart required to apply).

## Three Search Modes

Every item check lets you switch modes or toggle/edit individual mod filters (`Min` / `Max`) and re-run **Search with my filters**:

1. **Standard** *(default first estimate)*: exact base type, matched explicit/implicit/fractured/desecrated mods at **85%** of your values, resistances and attributes collapsed into pseudo totals, and low-value "junk" mods (light radius, reduced attribute requirements, small accuracy, life/mana per hit/kill, thorns, stun threshold) excluded.
2. **Narrow**: exact base type, **all** matched mods (including junk) at **90%**, item level filter for Normal/Magic bases (`ilvl - 2`), quality (`>= 10%`), rune sockets, and weapon pDPS/eDPS/DPS or armour AR/EV/ES at **90%**. Use this when an item looks valuable to pin down an exact listing price.
3. **Broad**: searches by **item-class category** (e.g. `weapon.bow`, `accessory.ring`) instead of exact base, using the **top 4 important mods** at **70%** in a `count (min = n-1)` group to find roughly similar items with lower tiers.

Stackable currency, fragments, runes, essences, soul cores, idols, omens, catalysts, distilled emotions, breach/abyss items, and uncut gems are priced **instantly** from **poe.ninja** (multiplied by stack size), avoiding trade search rate limits. Uniques and gear use the official Trade2 API.

## Better Price Predictions

Raw "lowest price" sorting is easily skewed by price-fixers and stale listings. Before estimating, listings go through:

1. Drop unpriced or unconvertible listings.
2. **Seller deduplication**: keep only each account's cheapest listing.
3. **Anti-bait filter**: compute the median `m` of the cheapest 10 sellers and drop suspicious listings below `0.35 * m`.
4. **Recency weighting**: `< 24h` = `1.0`, `< 3d` = `0.7`, older = `0.4`.
5. **Weighted quantiles**:
   - **Quick-sell**: 15th percentile (`q15`)
   - **Recommended list price**: 30th percentile (`q30`)
   - **High end**: 75th percentile (`q75`)
6. **Confidence badge**: `High` (`n >= 10` and `IQR / median < 0.6`), `Medium` (`n >= 5`), `Low` (`n >= 1`), `None` (`0`).
7. **Local k-NN model**: every fetched trade listing is saved to `observations.jsonl`. Once at least 8 similar items (similarity `>= 0.6`, same item class and league, within 7 days) exist locally, a secondary **Model estimate** line is shown.

## Loot Session Workflow (ToS-Safe Inventory Pricing)

GGG's Terms of Service enforce **one keypress = one server/game action**, so this app deliberately **does not** move the mouse or auto-scan your inventory grid.

Instead:
1. Open the **Session** tab (or press `Alt+K`) to turn **Capture Mode ON**.
2. In-game, hover over items you want to evaluate and press `Ctrl+Alt+C` once per item.
3. Each unique copied item joins the Session list and is priced sequentially in the background (currency via `poe.ninja` instantly, gear via rate-limited Trade2 Standard queries).
4. Review the total quick-sell/list value and per-item recommendations (**Vendor / salvage**, **List at X**, or **Worth it – run Narrow search**). Click **Narrow** on any promising item to refine it in the Item tab, or click **Export CSV** to save a report.

Every `Alt+L` check also adds the item to the current session.

## Rate Limit Safety

The client tracks official `X-Rate-Limit-Ip` / `X-Rate-Limit-Ip-State` headers separately for **search** and **fetch** policies, keeps a 1-request safety margin, honors HTTP `429 Retry-After`, caches identical queries in memory for 10 minutes, and shows a live countdown banner if waiting is required.

## Data Locations

All runtime data is stored under `%APPDATA%\poe2-price-overlay\`:

- `config.json` — league, hotkeys, filter percentages, thresholds, and UI preferences.
- `cache\stats.json`, `cache\items.json`, `cache\static.json` — Trade2 metadata (auto-refreshed every 24h).
- `cache\ninja_<league>.json` — `poe.ninja` exchange rates (auto-refreshed every 30m).
- `data\observations.jsonl` — locally logged trade listings used by the k-NN predictor.
- `session_YYYYMMDD_HHMM.csv` — exported Loot Session snapshots.

## Roadmap

- Tier-aware Broad search using `mods.json` tier tables from the companion crafting project.
- System tray icon and background-start option.
- Historical exchange-rate sparklines and trend alerts.
- Richer local k-NN feature weighting (base type, ilvl, weapon DPS, armour values).
- Optional official OAuth stash-tab reading once GGG exposes PoE2 stash endpoints.
