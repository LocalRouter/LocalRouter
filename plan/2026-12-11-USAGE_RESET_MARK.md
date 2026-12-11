# Usage reset mark inside the usage bar (v0.0.207)

## Problem

v0.0.206 added a usage-reset mark to the tray's usage panels. Review found:

- The mark sat in its own 13 px column beside the gauge. Every usage pane
  grew wider when a reset appeared, which pushed the menu-bar icons around.
- The "available" mark was a hollow ring that reads as a zero.
- The mark was per account, so Claude's Weekly bar showed three resets that
  only clear the Fable limit (`clears: ["seven_day_overage_included"]`), not
  the weekly one. The tray's "Reset now" would have spent one of them,
  because `choose_offer(None)` accepted any offer.
- The Usage menu was confusing:
  - "No resets available", "Reset now" and "Auto-reset at limit" appeared
    for accounts without resets;
  - one "N resets available" line lumped every kind of reset together;
  - a long-gone `Weekly · Oi` window still read "reset, waiting for new data";
  - "resets Tue 09:00" (window renewal) sat next to "3 resets available"
    (resets you can use).

## Design (approved from mockups)

- **Tray mark.** The approved mockups are in `/tmp/tray-mock/render2.py`.
  - The mark is the circular arrow (12×11 px), drawn **inside** the gauge.
    Pane width never changes.
  - It sits at the gauge's empty end when there is room (1 px from the end,
    1 px clear of the fill edge). Otherwise it sits at the filled end, cut
    out of the fill like the ruler ticks. It never straddles the fill edge.
  - The ruler tick under the mark is left out.
  - The ring and arrowhead use the outline's color (toned down in color mode,
    as the gauge outline is). Over the fill they are cut out.
  - Auto-reset armed adds a dot in the middle, in the bar's color. There is
    no letter.
  - Horizontal gauges (labels above) place the mark the same way along their
    length.
  - Number panels have no bar, so they show no mark and never widen.
- **Per window.** A bar shows the mark only when the account has a reset
  that clears that window. That means the reset clears every window, names
  that window, or clears `seven_day` and the bar is a model-scoped weekly
  window. Fable resets never mark the Weekly bar.
- **Same icon everywhere.**
  - The tray menu's reset rows use the arrow as a menu icon, rendered from
    the same pixels as the tray mark.
  - The auto-reset row uses the arrow with the dot.
  - The dashboard uses the same shapes as SVG.
  - Window renewal times use a clock and the word "renews" instead of a
    circular arrow and "resets".
- **Reset kinds.** `lr-usage` groups an account's resets by the limits they
  clear (`UsageAccountView.reset_kinds`) and names each group:
  - "Fable reset" (`seven_day_overage_included`, named as Claude Code
    names it);
  - "Weekly + 5-hour reset";
  - "5-hour reset";
  - "Full reset" (clears every window).

  The tray menu and the dashboard both list these groups. Each group offers
  "Use a … reset now", which redeems that group's offer that expires first.
  The action is disabled when:
  - the reset is usable only at the limit;
  - a reset is already being used;
  - every window it clears is known and has nothing used.
- **Menu cleanup.**
  - Accounts without resets show no reset rows.
  - The auto-reset row shows only when the account has a reset or auto-reset
    is on.
  - Windows whose renewal passed more than one window length ago (no longer
    reported) are hidden.
  - "renews" replaces "resets"; "runs out ~" replaces "limit ~"; stale
    windows read "renewed · waiting for new data".
- **Settings.** `TrayResetIndicator` becomes `Arrow` (default) and `Off`.
  `dot` and `tank` stay as serde aliases of `arrow`, so existing configs
  load. The settings control is "Reset mark: Arrow / None".
- **Safety.** `choose_offer(None)` (limit hit without a known window, or
  "use the best reset") only takes resets that clear the weekly limit or
  every limit. `redeem_now` with no offer refuses when the account lists
  resets but none of them is broad, instead of letting the provider default
  spend one.

## Checklist

- [x] `lr-config`:
  - [x] `TrayResetIndicator { Arrow (aliases dot, tank), Off }`
  - [x] test that old values load
- [x] `lr-usage`:
  - [x] `offer_clears`
  - [x] `choose_offer(None)` limited to broad resets
  - [x] `redeem_now(None)` refuses scoped-only inventories
  - [x] `ResetKindView` and `reset_kinds` in the account view
  - [x] `reset_kind_name`
  - [x] tests
- [x] `tray_graph.rs`:
  - [x] shared reset glyph
  - [x] in-gauge mark, both orientations
  - [x] no badge column
  - [x] menu icon rendering
  - [x] tests and the preview writer
- [x] `tray_usage.rs`:
  - [x] per-window badge
  - [x] window line wording
  - [x] hidden long-gone windows
  - [x] reset kind lines
  - [x] menu signature
  - [x] tests
- [x] `tray_menu.rs` and `tray.rs`:
  - [x] icon rows for reset kinds and auto-reset
  - [x] `usage_reset_use__{account}|{offer}` handler
- [x] Dashboard `usage-limits.tsx`:
  - [x] `ResetMarkIcon` (arrow, arrow + dot)
  - [x] per-kind rows with confirmation
  - [x] clock for renewal
- [x] Settings `appearance-tab.tsx`: Arrow / None
- [x] TS types, demo mock (`TauriMockSetup.ts`) and demo tray menu
      (`MacOSTrayMenu.tsx`) in sync
- [x] Validation:
  - [x] clippy `-D warnings` and fmt check (rustup stable)
  - [x] targeted tests: `lr-config`, `lr-usage`, `localrouter`
  - [x] `npm run test:unit` and `npm run build`
  - [x] website `build:check`
  - [x] rendered previews checked by eye
- [x] Plan review: implementation against this plan
- [x] Test coverage review of new and changed code
- [x] Bug hunt: re-read the diff
- [ ] Commit and push
- [ ] Hosted CI on the exact SHA
- [ ] Release v0.0.207:
  - [ ] dispatch `release.yml`
  - [ ] monitor to completion, including Docker
  - [ ] verify assets and `latest.json`
  - [ ] record the result

## Implementation notes

- Number panels have no bar, so they show no mark (and never widen).
- The dashboard also hides windows no longer reported for a whole window
  length (`listedWindows`), the same rule as the menu's `menu_windows`.
- Menu icons are fixed-color images (Tauri menu icons cannot be macOS
  template images): the mark's shapes supersampled at 36 px, in a gray that
  reads on light and dark menus.

## Not verified

The link between Claude's `limits[]` row "Fable" (`seven_day_fable`) and
the grants' `seven_day_overage_included` could not be checked against a live
usage response, so the Fable bar does not show the mark for Fable resets.
The menu and dashboard list them as "Fable resets".
