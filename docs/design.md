# Design system

Nod is a quiet utility: it lives in the tray and is opened to check on something or change a setting. The window
borrows from tools in the same family — Linear and Raycast (dense, keyboard-friendly lists, neutral surfaces, one
accent colour), Tailscale and 1Password (a status-first home, settings as calm grouped cards), GitHub Desktop (a list
with a detail pane). What we took and why:

| Reference | Taken | Why |
|---|---|---|
| Linear | 13 px base text (shown at 115 %), neutral greys, colour only for state, list + detail split | Review history is scanned, not read |
| Raycast | Grouped settings with one-line descriptions, toggles on the right | Plugin settings are many small choices |
| Tailscale | Home screen answers "is it working?" first, with the fix next to the problem | That is the first question every time |
| GitHub Desktop | Sidebar of places, detail pane, platform-native window chrome | Familiar to the audience |

## Information architecture

- **Overview** — one status line under the title (and a banner with the fix only when something is wrong — including
  a code host or engine in use that fails its local check, said with its consequence: no requests from that account,
  reviews failing, or "using the backup engine for now" when the backup works), then the
  digest: one sentence that answers "does anything wait on me?" (open PRs Nod did not approve, or whose review failed,
  with up to three of them as shortcuts and what is reviewing or waiting for CI right now), one sentence on the last
  seven days — rolling, not the calendar week, so a Monday is not empty — ("reviewed 8 PRs in 39 rounds, approved 6,
  held back 1 with a high-severity issue"), and those seven days drawn next to it. A reason is never invented: a
  review with no recorded reason says so, and after an error the digest does not claim that nothing waits on you. Then the plugins in use as a short chain and the latest reviews grouped by day, newest first; rows that
  wait on you are flagged in place, never pinned. No strip of today's counters: most days it read "0 0 0 0".
- **Reviews** — every review: search, filter by outcome (approved / not approved / in progress / failed), detail pane
  with verdict, reasons and findings. A PR reviewed more than once shows its rounds as small stacked columns (one per
  review, by severity) with a sentence ("5 reviews: high and medium issues went from 6 to 1"); earlier rounds stay
  folded.
  "Review a PR by hand" (dry run / track) lives here.
- **Plugins** — list and pane, like macOS System Settings or Raycast's extension settings. The list groups code
  hosts (accounts, with "+" to add one), review engines (plus the per-repository rules), notification channels and
  third-party plugins; each line shows its state (On / Off / Default) so the list is also the summary. The pane shows
  the selected one: what it is, what it can see/do, its settings and its self-test. Opening the page checks every
  account and engine in use with the saved settings and no model call; a broken one says "Not working" (or "Needs a
  look") in the list instead of "On", and its pane leads with the problem and the fix, above the settings. A clean result the page found by itself
  is not repeated where the pane already says it (GitHub's account section names who is signed in). GitHub's
  Enterprise and token fields (and Feishu's Lark address) fold under one line, as in Setup, open when one is in use.
  An empty pane says what happens now and what it is for ("every repository is reviewed by Claude Code; add a rule to
  send my-org/infra to Codex"), never a bare "None".
- **Empty lists say why.** A search that finds nothing names what was searched and offers "Clear search" (the field
  also clears with Esc or its ×); an empty filter says what it means — "No failed reviews" is good news, not "No
  matching reviews". A search inside a filter that finds nothing says so and offers to search all reviews, since the
  filter may be what hides it. Narrow windows show the list, then
  the pane with a back link.
- **Settings** — one group at a time behind a segmented control: general (language, theme, start at sign-in),
  review (which PRs are reviewed and which are approved: each opens with one sentence that reads the lists back — "Nod reviews only PRs in my-org/*, except those by renovate[bot]" — then the four lists as a repository/author by only/never grid, so empty fields no longer have to be decoded as "everything"; automatic approval with its fixed rules listed one per line, the always-approve
  list, the comment footer, and "Running" — timeouts, retries, polling — folded at the end), about (files, version).
- **Setup** — first launch: code host → review engine → notifications → done. One option per line; the picked option
  opens its settings right below itself; the step buttons stay fixed at the bottom. GitHub leads with "Sign in" (the
  same device flow as Plugins) and checks by itself once signed in; settings that work as they are (catalog fields
  marked `optional`: Enterprise, a token, a detected CLI path, the default model) fold under one line. The engine
  step checks on its own when nothing it needs is empty, so "Next" is ready without hunting for a button.

## Window

- The title bar is the system's (keeps Windows snap layouts and native buttons); the window is given the app's theme
  so it is dark over a dark page.
- The window never scrolls; panes do, with thin scrollbars that fade into the background.
- Rows rather than cards: a list is one bordered container with dividers, not a stack of cards. Cards only group
  settings.
- Colour means state. Capability tags are neutral outlines; only warnings ("cannot be withdrawn", "no system sandbox")
  are amber. Status words are coloured text, not filled pills, in lists.
- Numbers get words: "3 findings · 1 high", never bare coloured counters. A chart always comes with the sentence it
  proves and a legend.
- States follow the approval, not the comment: comments always go up, so a review reads "approved", "not approved"
  (with the reason), "waiting for CI" or "reviewing" — never "commented" as if it were the opposite of approved.

## Tokens

Colours, type, spacing, radius, elevation and motion are in [`DESIGN.md`](../DESIGN.md) at the repository root (the
[DESIGN.md format](https://github.com/google-labs-code/design.md), which design tools and coding agents read). Tailwind
CSS v4 is the sole global CSS standard: tokens and base rules live only in `ui/styles.css`, and component/page styles
live inside encapsulated TSX components.

## Feature layers

Configuration and review features follow three boundaries.

- **Configuration domain** — `src-tauri/src/config/` owns the persisted model, legacy upgrades, repository matching and
  profile resolution. `config.rs` aggregates the public configuration API. `config/profile.rs` owns named profile data
  and expansion into an effective repository configuration. Its serde-skipped task and input handles use the shared
  `review_context` primitive during execution. The persisted configuration remains independent of the database,
  keychain and review adapters.
- **Adapters and runtime context** — `src-tauri/src/config_store.rs` is the database adapter for loading and saving
  settings. `src-tauri/src/review_context.rs` owns task budgets, source windows and protocol failures that exist only
  during a review. `forge::account_token` resolves code-host credentials at the forge boundary.
- **Review application** — `src-tauri/src/review.rs`, `src-tauri/src/engine/` and `src-tauri/src/reviewer/` consume an
  effective configuration and run the review pipeline. Runtime code resolves a repository profile before it evaluates
  policy, model selection or delivery conditions.
- **UI domain and presentation** — `ui/settings/profile-domain.ts` contains pure profile, preset and model-capability
  functions. `ui/components/review-profiles.tsx` and `ui/pages/settings.tsx` render and edit through those functions.
  `ui/review-presets.ts` remains a compatibility export for existing callers.

New profile rules belong in the configuration domain, persistence stays in `config_store`, review execution stays in
the application layer, and UI modules should depend on domain helpers through typed callbacks instead of duplicating
matching or migration logic. Lower layers may be used by the layers above them. Storage and credential adapters do not
reach back into configuration or review execution.

## Writing

Short, plain, second person. Say what happened and what to do. Chinese and English are written separately, not
translated word for word. Technical detail goes behind "Details".
