---
version: alpha
name: Nod
description: Design tokens and rules for Nod, a quiet tray utility that reviews pull requests. Light values below; dark values in Colors.
colors:
  primary: "#405CF5"
  primary-hover: "#314CE2"
  on-primary: "#FFFFFF"
  focus: "#405CF5"
  link: "#344EE0"
  window: "#F4F5F7"
  panel: "#F7F8FA"
  panel-raised: "#FFFFFF"
  border: "#E5E7EB"
  text: "#111827"
  text-dim: "#4B5563"
  fill-hover: "#EEF0F4"
  fill-selected: "#E4E7EE"
  ok-text: "#0F7B4B"
  warn-text: "#B45309"
  error-text: "#DC2626"
  error: "#DC2626"
  on-error: "#FFFFFF"
typography:
  title:
    fontFamily: "Inter Variable, Noto Sans SC Variable, PingFang SC, Microsoft YaHei UI, sans-serif"
    fontSize: 20px
    fontWeight: 600
    lineHeight: 1.3
  body:
    fontFamily: "Inter Variable, Noto Sans SC Variable, PingFang SC, Microsoft YaHei UI, sans-serif"
    fontSize: 13px
    fontWeight: 400
    lineHeight: 1.55
  label:
    fontFamily: "Inter Variable, Noto Sans SC Variable, PingFang SC, Microsoft YaHei UI, sans-serif"
    fontSize: 13px
    fontWeight: 500
    lineHeight: 1.3
  caption:
    fontFamily: "Inter Variable, Noto Sans SC Variable, PingFang SC, Microsoft YaHei UI, sans-serif"
    fontSize: 12px
    fontWeight: 400
    lineHeight: 1.4
  code:
    fontFamily: "Cascadia Code, SF Mono, ui-monospace, Menlo, Consolas, monospace"
    fontSize: 13px
    fontWeight: 400
    lineHeight: 1.6
rounded:
  sm: 7px
  md: 10px
  lg: 12px
  xl: 16px
  full: 999px
spacing:
  sp-4: 4px
  sp-8: 8px
  sp-12: 12px
  sp-16: 16px
  sp-24: 24px
  sp-32: 32px
  btn-h: 30px
  row-h: 52px
  touch-min: 44px
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.on-primary}"
    rounded: "{rounded.md}"
    height: "{spacing.btn-h}"
    typography: "{typography.label}"
  button-primary-hover:
    backgroundColor: "{colors.primary-hover}"
    textColor: "{colors.on-primary}"
  button-secondary:
    backgroundColor: "{colors.fill-hover}"
    textColor: "{colors.text}"
    rounded: "{rounded.md}"
    height: "{spacing.btn-h}"
  button-ghost-hover:
    backgroundColor: "{colors.fill-hover}"
    textColor: "{colors.text}"
  button-danger:
    backgroundColor: "{colors.error}"
    textColor: "{colors.on-error}"
    rounded: "{rounded.md}"
  input:
    backgroundColor: "{colors.window}"
    textColor: "{colors.text}"
    rounded: "{rounded.md}"
    height: "{spacing.btn-h}"
    typography: "{typography.body}"
  page:
    backgroundColor: "{colors.window}"
    textColor: "{colors.text}"
  sidebar:
    backgroundColor: "{colors.panel}"
    textColor: "{colors.text-dim}"
  card:
    backgroundColor: "{colors.panel-raised}"
    rounded: "{rounded.lg}"
    padding: 16px
  card-outline:
    backgroundColor: "{colors.border}"
  menu:
    backgroundColor: "{colors.panel-raised}"
    textColor: "{colors.text}"
    rounded: "{rounded.lg}"
  list-row:
    textColor: "{colors.text}"
    height: "{spacing.row-h}"
  list-row-selected:
    backgroundColor: "{colors.fill-selected}"
    textColor: "{colors.text}"
  meta-text:
    textColor: "{colors.text-dim}"
    typography: "{typography.caption}"
  focus-ring:
    backgroundColor: "{colors.focus}"
  link:
    textColor: "{colors.link}"
  status-ok:
    textColor: "{colors.ok-text}"
  status-warn:
    textColor: "{colors.warn-text}"
  status-error:
    textColor: "{colors.error-text}"
---

# Nod

How Nod looks and behaves. Tailwind CSS v4 is the sole global CSS standard: `ui/styles.css` is the only stylesheet
in the repository (design tokens, `@theme inline` mapping, base browser rules, and minimal `@utility` helpers).
Component and page styles live inside encapsulated TSX primitives (`ui/ui.tsx` and `ui/components/`), never in extra
`.css` files. Information architecture, window behaviour and writing are in `docs/design.md`. Read both before changing
the interface.

## Overview

A quiet utility: Nod lives in the tray and is opened to check on something or change a setting. It borrows from tools
in the same family — Linear and Raycast (dense lists, neutral surfaces, one accent colour), Tailscale and 1Password (a
status-first home, settings as calm grouped cards), GitHub Desktop (a list with a detail pane).

- **Style**: restrained utility; cool neutral greys; colour only for state and the one primary action.
- **Text density**: minimal. A label or help line has to earn its place; field help sits behind an ⓘ tooltip.
- **Signature**: none beyond the indigo accent of the logo. Nothing decorative.

## Colors

- Follows the system theme; the user can force light or dark. Front matter lists the light values. Dark: window
  `#111215`, panel `#15171B`, cards `#191B20`, hover `#22252D`, pressed `#2A2E38`, text `#EFF1F5` / `#9CA3AF`,
  accent `#5472FF` (as text `#8BA3FF`), states `#34D399` / `#FBBF24` / `#F87171`.
- Neutrals are one cool grey; neighbouring layers differ by a few percent of lightness, so surfaces separate by tone
  and a soft shadow rather than by lines.
- Colour means state. Status words are coloured text in lists, not filled pills. The accent is for the primary
  action, links, focus and selection only.
- Every text colour is at least 4.5:1 on the surface it sits on; chart fills use the brighter `*-fill` shades, which
  are never used for text.

## Typography

- Inter for Latin letters and digits, Noto Sans SC (Source Han Sans) for Chinese; both bundled.
- 13 px body, 12 px secondary, 15/20 px headings, designed at 100 % and **shown at 115 %**: the window's web view is
  zoomed to 1.15 (`UI_ZOOM` in `src-tauri/src/app/mod.rs`), so body text reads like 15 px. Use the browser-style web
  view zoom, not CSS `zoom`, so media queries stay in step. Window sizes in `tauri.conf.json` are 115 % of the
  designed sizes (designed default 960 × 680, minimum 720 × 520).
- Weights 400 / 500 / 600; one step lighter in dark mode. Counting digits are tabular.

## Layout

- 4 px grid: 4, 8, 12, 16, 20, 24, 32.
- Reviews: list on the left, detail or the overview on the right. Plugins: list and pane. Settings: one group at a
  time behind tabs. Narrow windows show the list, then the pane with a back link.
- The window never scrolls; panes do.
- Controls are 30 px high, list rows 52 px.

## Elevation & Depth

- Cards, lists and choices float on a soft shadow (a 4 % ring plus a small drop); no hard borders.
- The selected or current item is lifted on a white (dark: raised grey) surface with a slightly stronger shadow
  instead of being tinted.
- Only menus and dialogs get the large pop shadow.

## Shapes

7 px controls and badges, 10 px tiles and segmented tracks, 12 px cards, 999 px pills.

## Motion & Micro-interaction

- 120 ms ease-out for hover and expand, 200 ms for panes and dialogs.
- Buttons, switches and choices shrink slightly when pressed (to 96 %; rows to 98.5 %) and spring back. Nothing else
  overshoots.
- None of it when the system asks for reduced motion.
- Every async action shows progress in place, success briefly, errors inline next to the control with the fix.

## Voice & Content Strategy

- Short, plain, second person. Say what happened and what to do. Chinese and English are written separately, not
  translated word for word. Technical detail goes behind "Details". More in `docs/design.md` (Writing).
- **One word per thing.** GitHub's approval is "approve" in both languages — the button is 「直接 approve」, the
  column is 「approve 率」, never 「通过」. 「通过」 is kept for things that pass (CI, the approval rules).
- Numbers get words: "3 findings · 1 high", never bare coloured counters. A chart always comes with the sentence it
  proves and a legend.
- Short labels never wrap: a sub-line under a figure is a fraction ("1/3"), not a sentence.

## Components

- **Buttons**: one primary per view (the accent); secondary is a light fill; icon buttons carry a tooltip and an
  accessible name.
- **Lists**: one container with dividers, rows rather than cards. Rows that wait on the user say why in place.
- **Menus**: drawn by the app; never the native `<select>` or `<datalist>`.
- **Settings**: grouped cards; text fields label-above, toggles on the right; a list of rules is one per line, never
  in columns.
- **Blocks on the overview** each have a small grey title ("Engine comparison", "Plugins in use"); a row of marks is
  never left without one.
- **Plugin tiles**: the product's initial in its brand colour on a light tint, with a thin ring; no bundled
  third-party logos.

## Do's and Don'ts

- Do keep the window readable at its default size: check screens at 115 % before shipping.
- Do keep rows of meta information wrapping cleanly: separators belong to the item after them and are clipped at the
  start of a line.
- Don't put sentences of different lengths into a multi-column grid; one per line.
- Don't add a line of explanation where a clearer label or layout would do.
- Don't use filled pills for status in lists, or colour that does not mean a state.
