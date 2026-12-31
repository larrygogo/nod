# Changelog

All notable changes are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/) and the
project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.16] - 2026-12-31

### Added

- Named review profiles with repository pattern binding, per-profile engine, model, timeout, request limit, and approval overrides, plus automatic migration from legacy global and per-repository settings.
- Static review `verification_notes` for checks left to CI or manual confirmation. Notes stay attached to each round without counting as findings or blocking automatic approval on their own.
- PR author avatars in the Reviews list and author filter menu (#39).

### Changed

- Migrated frontend styling to Tailwind CSS v4 with a single global stylesheet (`ui/styles.css`) and refreshed the Overview, Reviews, Plugins, Settings, and Setup interfaces.
- Separated configuration persistence (`config_store`) and runtime review context (`review_context`) from the configuration domain layer.

### Fixed

- Stop infinite retry loops when the remote PR ref repeatedly disagrees with host metadata during checkout (`HeadMoved`). Nod now refreshes PR metadata first, marks closed PRs as closed, resets the retry counter when the host head or base moves, and fails with a clear error and coverage hold after 3 consecutive mismatches while logging short expected vs. fetched SHAs.
- Detect HTTP 400/422 OpenAI Chat Completions errors caused by `reasoning_effort` conflicting with function tools and return a fixed actionable hint to switch to the OpenAI Responses protocol without echoing upstream response bodies or triggering the Gemini native protocol banner.
- Include truncated `issue_id` and status details in `invalid or repeated resolution` and `conflicting issue IDs` errors, and classify `conflicting issue IDs` as a reply validation error in the UI.
- Fixed author dropdown clipping in Reviews (#39) and included follow-up display, review pipeline, security adapter, and statistics fixes (#40).

## [0.1.15] - 2026-12-25

### Added

- Linked review for two or three PRs on one account. Preview revisions, compare field types and rollout order locally, and review the group again after changes. Automatic delivery is limited to comments.
- Optional versioned acceptance criteria, repository standards and six built-in checks with local observation, formal and required modes. Reviewers can record feedback, approve time-limited hints and opt into Feishu feedback buttons per repository.
- Choose Single agent, Smart or Multi-agent per repository. An enabled API lead can plan scoped reviews, request follow-ups and summarize evidence. Task details show model calls and progress. Two independent full reviews are available in all modes.
- Optional caller checks for Rust, Go, Python and JS/TS. Targeted rechecks can now examine removed guards or use an independent model. All new checks are opt-in.
- Resume interrupted reviews against the original deadline and request budget. The review detail shows usage. Set `review.max_requests` to limit model API requests, CLI launches and plugin review calls per run. The default is unlimited.
- In Plugins, use **Test** beside a model to send it a short request with your current settings. The row shows the elapsed time and any error, even for models with zero weight. No PR is needed.
- Track delivery receipts and recover partial or uncertain reviews. Review details show pending actions.

### Fixed

- Use Bearer authentication for native Gemini relays at `/v1beta` during model discovery, testing and reviews. Editing an endpoint now clears outdated sync errors.
- Stream Chat Completions reviews and rechecks to reduce gateway timeouts during long reasoning. Nod still accepts JSON replies and falls back when an endpoint rejects streaming.
- Simplify review details. History lists every round, including the current one, with its time and issue counts by severity. Failed rounds explain the cause in plain words.
- Show who checked what on the review itself instead of a separate tab. Each check has a readable name, what it was asked to look at, its files, its conclusion and how often it was retried. Every issue names the checks that found it, and history marks multi-agent and two-model reviews. Reviews from before this version lack these details.
- When a dual-model review has only one usable model, finish one full review and keep the result local instead of stopping at once. The review explains what is missing and links to the settings.
- Required caller checks no longer hold a review because a `.env` file or template changed. When a check does need a person, the reason now says which files to look at.
- Keep the page still when a scrollbar appears.
- Keep finished tasks when a model service fails during a multi-agent or dual-model review. Nod moves the affected full review to another enabled model, or pauses and resumes the unfinished tasks before the deadline. Outages do not use up attempts.
- Wait out short API rate limits and continue the same task. Parallel tasks using the same address and key wait together, instead of failing, changing models and pausing the whole review.
- Start a new review when Nod, its settings or the PR content changed during a review. After three new starts for one commit within an hour, Nod asks for a manual check.
- When new comments arrive, recheck only the tasks that reported or closed an issue.
- Ask once more after a malformed or contradictory task reply. Keep issues found outside a task's assigned files when they include evidence.
- Keep failed and incomplete reviews in the offline benchmark and separate holdout cases from tuning data.

## [0.1.14] - 2026-12-21

### Added

- Review merge requests on GitLab.com and self-managed GitLab. Add a GitLab account under Plugins, or paste an MR link or `group/project!123` in Reviews after setup.

### Fixed

- Keep polling other code hosts if one saved account has an invalid address, conflicting ID or unsupported platform. The account check in Plugins reports the problem.
- GitLab, Gitea and Gitee REST requests now trust private CAs installed in the system certificate store alongside the bundled public roots.

## [0.1.13] - 2026-12-21

### Fixed

- Fixed `unknown previous issue` when reviewing a PR first reviewed by an older version of Nod. Full reviews now include earlier findings even when the old record lacks target branch or merge base information.
- Keep new findings separate when a model reuses the same ID in different batches. Nod still requires an outcome for every previous finding.
- When a Gemini relay rejects cross-protocol requests, Nod now explains how to configure Google GenAI and the relay’s `/v1beta` endpoint.

## [0.1.12] - 2026-12-21

### Changed

- Before posting a review, Nod checks the PR head and merge base against freshly fetched Git refs. If the diff has changed, Nod discards the old verdict and reviews the PR again.

### Fixed

- Fixed `PR target moved during checkout` when the host reports an outdated target SHA. A push to the PR during checkout no longer consumes a review attempt.
- Exclude Rust test bodies from targeted recheck triggers when the test attribute falls outside the diff. Feishu cards distinguish incomplete reviews from reported issues.
- Give targeted rechecks up to five minutes by default within the remaining review time. API rechecks reserve time for the verdict. Adjust the limit under **Settings → Reviewing → Running**, which now stays expanded.

## [0.1.11] - 2026-12-21

### Added

- When an initial review recommends approval, recheck selected risky changes in a fresh context and require evidence from the diff. This can incur extra model charges. Turn off **Targeted recheck** under **Settings → Reviewing → Running** or set `review.targeted_recheck = false`.

### Fixed

- Keep coverage failures across retries and restarts. Correctly account for small diff pages, revalidate comments before posting and keep late review receipts from completing a newer commit. When coverage is incomplete, try to dismiss earlier automatic approvals and continue tracking new pushes.
- Check the patch against Git’s changed-file list and require file-based engines to acknowledge each section. External review plugins must return the new `coverage` array described in [docs/plugins.md](https://github.com/larrygogo/nod/blob/v0.1.11/docs/plugins.md).
- Discard stale verdicts after retargeting or a change of merge base, including when resuming a review after a restart.
- Keep the strongest severity and its evidence when batches report the same issue. Flag binary changes for manual inspection without repeatedly requesting unavailable content.

## [0.1.10] - 2026-12-18

### Review coverage

- Large pull requests whose pending diffs exceed a single API context window are now split into module-grouped batches (migrations, persistence, auth and config first, then runtime code, then tests and docs) and merged into one verdict, avoiding repeated cache evictions and partial reviews. Remaining batches adapt if the endpoint reports a smaller context window, and transient 502/503/504 gateway errors are retried briefly before failing a review.
- `get_diff` now accepts a `paths` array to fetch several small changed files in one tool call while tracking exact coverage for each file returned.
- The mid-review batching reminder no longer tells models to conclude or write `unable_reason` while unread diffs remain; when a model still gives up early with unread files and ample review time left, Nod nudges it to continue reading before accepting an incomplete verdict.
- Reviews now require every changed PR file to be covered, including low-value files, opaque diffs, lockfiles, snapshots, compressed artifacts and binary changes. Incomplete coverage blocks completion and approval.
- Incremental reviews persist unseen minor files so files missed in an earlier run cannot be treated as reviewed later.

## [0.1.9] - 2026-12-17

### Fixed

- Reviews now finish when a model reports resolved comments but Nod has no prior findings to close. This fixes
  unnecessary retries and failures with the message `invalid or repeated resolution`.
- Review history now names the engine and model that returned an invalid verdict, including when a fallback
  engine took over.

## [0.1.8] - 2026-12-17

### Review progress

- Enable **Show review progress on the PR** in Settings → Reviewing → PR comments to show which commit Nod is
  reviewing on GitHub, Gitee or Gitea. Nod updates the same comment when the review ends or runs again.
- After a restart, Nod resumes interrupted reviews and catches up on pending comment updates. It preserves manual
  edits and skips progress comments during dry runs.

### Review accuracy

- Recheck the full PR when its merge base changes, history is rewritten, or a revision touches files outside the current PR diff. Earlier findings stay available for follow-up.
- API searches flag incomplete results and identify large files skipped. Reviews check the source of disputed business rules and seek evidence before reporting missing code.

### Diagnostics

- Enable **Review debug logging** in Settings → General to trace timings, API usage, tool calls, retries and
  approval decisions by PR and commit. On Windows, the log also records the review worker's private memory usage.
- Contributors can replay seven snapshots from five past PRs to compare review accuracy, runtime and memory use.

## [0.1.7] - 2026-12-16

### Review timing

- Open a review to see when it was requested and how long each round took.
- The overview shows total review time and average time per round over the last seven days. Both figures count
  successful rounds with a recorded duration.

## [0.1.6] - 2026-12-16

### Model settings

- Choose reasoning effort, temperature and output limits in the plugin settings. Advanced JSON remains available for custom parameters.
- Nod adapts to unsupported API parameters and isolates invalid notification channels so other channels keep working.

### Reviews and approvals

- Nod tracks findings across revisions, preserves their PR links outside diff hunks and requires verification notes for medium and high severity findings.
- Approving a previously reviewed commit no longer posts the same inline comments again.

### Fixed

- The reviewer now trusts system certificates alongside bundled roots for API connections.

- When a restart interrupts posting, Nod resumes the saved review on the first poll and checks the latest commit and CI status before posting.

### Desktop reliability

- Nod uses indexed queries for the tray and review list, reuses unchanged results, and loads the full review when you select a PR.
- Nod limits subprocess output and rejects oversized review responses before parsing them.
- On Windows, Nod can restart after a desktop crash and suppresses repeated restarts within five minutes. Allocation failures and aborting panics can produce a local diagnostic log and minidump in the data directory's `crashes` folder. The latest dump for each process role may contain sensitive stack data.

## [0.1.5] - 2026-12-13

### Reviews and approvals

- Dry runs skip automatic approval even when a review fails. Nod checks the latest commit and PR state before approving after a failed review, and skips direct approval on drafts.
- Duplicate approval requests for the same commit are skipped. Nod remembers earlier direct approvals for withdrawal and shows errors when a withdrawal fails or is interrupted.
- Reviewing again uses the original account. Cancellation is scoped to the account and commit. Pending requests survive worker restarts and retain model choices across connection failures.

### Engines and models

- The window shows how much of a review's input came from the endpoint's prompt cache: on each review (with the token
  counts on hover) and per engine and model in the engine comparison. A PR's latest review from 0.1.4 shows it too;
  earlier reviews and engines that do not report their cache (Codex, Antigravity, endpoints that leave it out) show
  nothing.
- The engine comparison shows the tokens each engine and model used (input and output, with the share read from the
  prompt cache under it, the split on hover), and a total line under all of them. Reviews now keep their output
  tokens too, and Kimi Code's usage is read from its session log. Only reviews that reported their usage count: the
  hover says how many did not.
- The engine comparison is easier to read: one figure per cell (the counts behind a rate are on hover), a rate from
  fewer than five cases is shown grey and without a colour, and an engine's models are folded under it until asked
  for. At the default window size the volume column moves to the name's hover so the names keep their room.

## [0.1.4] - 2026-12-10

### Engines and models

- One engine can take part with several models, each with a weight (`review.pool`): each review draws an engine and
  model by weight, and when it fails the next is drawn the same way. Plugins shows the chance of each model going
  first. Settings without a pool review as before.
- An API engine can have a picture of its own: up to two characters on a plain or gradient colour, solid or outlined,
  or an uploaded image. It shows wherever the engine does.
- The engine comparison shows each model under its engine when there is more than one, and the stats of one engine
  or one model can be cleared (counted again from now) and restored, apart from the others. No review is deleted.

- A long API review costs far less. Once the conversation filled the model's context, each turn took out one old
  result near its start, so the endpoint's prompt cache never matched and every turn was paid in full; it now makes
  room for many turns at once, and the turns in between only add to the end. Requests over the OpenAI protocols carry
  a `prompt_cache_key` that stays the same through a review (left out when the endpoint refuses it), and requests over
  the Anthropic protocol mark the system and the end of the conversation for the cache.
- More of a long API review comes from the prompt cache. How much room a cut makes now follows the turns so far
  (room for about 30 more, keeping at least 40% of what was read), and the first message gives up its diffs once
  for many turns instead of a little in every turn, which changed the whole conversation each time. The Anthropic
  protocol also marks the end of the turn before, which a turn with many calls had put out of the cache's reach.
- Each review records its input tokens and how many came from the endpoint's prompt cache (API engines that say so,
  and Claude Code), and the log gives the share for every API review.
- A newer commit of a PR reviewed before is reviewed for what changed since that review, not read whole again: the
  engine gets the change since (in the PR's own files) and the earlier findings, checks each of them against the code
  now and keeps the ones that still hold. The review says which commit it built on. A change since that is large next
  to the whole PR (a rebase, a rewrite), an earlier review that could not conclude, or *Review again* on the same
  commit reviews the whole PR as before. With the API engine, files the newer commits leave alone are not sent again.

### Storage

- Settings and review records now live in a local database (`nod.db` in the data folder) instead of `config.toml`,
  `state*.json` and the small hand-over files between the window and the reviewing process. On the first start the old
  files are read in and kept beside themselves with `.bak` added. Secrets stay in the system keychain.
- *Export settings* and *Import settings* in Settings write and read the settings as a TOML file. The settings file can
  no longer be edited in place; *Config folder* is gone from Settings.

### GitHub

- Nod asks GitHub far less often, so other tools signed in as the same user no longer push it over GitHub's limit
  together. Review requests are noticed through the notification inbox, looked at as often as GitHub asks (once a
  minute); an unchanged inbox costs nothing. The full "review requested from me" search runs when a review request
  shows up there, and every ten minutes anyway. Other reads send the `ETag` of last time, and an unchanged answer
  (HTTP 304) does not count against the limit either. A token that cannot read notifications searches every poll as
  before.
- When GitHub says to slow down (its secondary rate limit, or the hourly allowance used up), Nod stops asking until
  the time GitHub gives, or for a pause that grows from one minute to fifteen. Before, it kept polling every 30 seconds,
  which only made the limit last longer.
- A rate limit no longer sends a "whole round failed" notification at once: it is told only once it has lasted ten
  minutes, in words ("GitHub has been rate limiting this account…"), and the tray icon stays calm until then.

### Reviews

- No more default and fallback engine: each review draws one of the engines switched on at random and, when it fails
  for any reason (out of quota, signed out, a timeout, an answer that is not a verdict), the next one takes over,
  until one gives a verdict. A per-repository rule still names the engine tried first there. Older settings switch on
  what they used: the default engine, and the fallback unless it was switched off.
- Reviews report fewer and calmer issues: medium now needs concrete steps a user takes in the main flow that end
  in a visible error (timing, races and retry-after-failure cases are low); pre-existing issues are reported only
  when high; and an issue carried over from earlier comments is repeated only while it is still medium or high.
- The engine comparison on the overview has a *Manage* dialog: drag the engines into any order, switch off the
  ones you do not want to see, and reset the statistics to count only reviews from now on (no review is deleted;
  *Count all reviews* brings them back). These settings are kept on this computer.
- The repository and the author in a review's header open a menu: show only their reviews, open them on the web,
  copy the PR, stop reviewing them, only comment instead of approving, and (for an author, after a confirmation)
  always approve. Each one is saved at once and shows its reverse once set.
- *Review* (a pasted PR) and *Review again with a model…* (in a review's ⋯ menu) can pick the engine and model for
  that one review; it goes first, and the engines switched on still take over if it fails.
- While a review runs, its page says which engine and model are at it ("Reviewing with Kimi Code · K3.1 Pro…"), and
  the last attempt's failure is no longer shown as if it were current.
- The model menu is no longer cut off inside a dialog, and picking a model in Plugins no longer reopens the menu.
- Every engine's model is picked from a list instead of typed: Kimi Code and Codex list their own models
  (`kimi provider list --json`, `codex debug models`), Claude Code and Antigravity take theirs from the public
  models.dev catalog, an API engine from its endpoint. The list syncs whenever the settings open (the last one shows
  at once), and picking an API model fills in its context length.
- The OpenAI-compatible API engine takes extra request parameters: *Extra request parameters* in its settings
  (`[review.api] params`), a JSON object merged into every request, such as `{"temperature": 0.2, "top_p": 0.9}`
  or `{"reasoning_effort": "high"}`. `null` leaves a default out (`{"temperature": null}`). Nod's own fields
  (`model`, `messages`, `tools`, `tool_choice`, `stream`) cannot be set.
- A finding without `introduced_by_pr` (Kimi Code leaves it out now and then) no longer fails the whole review with
  "malformed verdict": it counts as the PR's own on a changed line and as pre-existing elsewhere, so it still holds
  the approval where it should.
- A model that takes no temperature (`temperature is unavailable on this model`) is asked again without it. Before,
  every review with such a model failed, after first falling back to the diff alone as if the endpoint had no tools.

## [0.1.3] - 2026-11-30

### Reviews

- Pre-existing issues no longer read as the author's: an issue the engine noticed in code this PR did not change gets
  no comment on a line and is not in the PR's list of findings. All of them go into one folded block at the end of the
  review ("N pre-existing issue(s): not introduced by this PR, they do not hold the approval"), each marked
  **[pre-existing]**, and they no longer hold the approval, even a high one. An issue on a line outside the diff counts
  as pre-existing whatever the engine said.
- Pre-existing issues are marked the same way everywhere. On the Feishu / Lark card they come after the PR's own
  issues with a *Pre-existing* tag, and the header counts only the PR's own ("1 finding · Pre-existing 2", or "No
  issues introduced by this PR"). In the app they are a group of their own under the PR's findings, each tagged, and
  the review list counts them apart ("1 pre-existing" instead of "1 high").
- The engine reports a pre-existing issue only when this PR's feature hits it or it is high, not every problem it
  happened to see while reading files; issues raised in earlier comments are carried over only when they relate to
  the change.

### Queue

- Several pull requests are reviewed at the same time: 3 by default, set in Settings → *Review runs* ("PRs reviewed
  at once", `[review] concurrency`, 1 to 16). One long review no longer holds up every PR behind it. Two commits of
  the same PR still take turns.
- A commit is reviewed once. A PR could be queued again in the seconds between its review finishing and the review
  going up, so the same commit was reviewed, and approved, twice.
- A new commit stops the review of the previous one at once, instead of letting it run to the end and throwing the
  result away.

## [0.1.2] - 2026-11-26

### Notifications

- Feishu / Lark app: *Connect Feishu* opens Feishu in the browser, where you pick one of your apps or create one; Nod
  fills in the App ID, the secret and you as the recipient. Nothing to copy from the developer console; typing the ID
  and secret is folded away. The page shows the app by its name ("Connected to Nod") and the recipient by name, also
  after a restart and for settings made before; an app that can no longer be used (wrong secret) is marked red.
- The recipient can be someone else found by signing in: *Authorize with Feishu*, tap Authorize, and Nod fills in
  their open_id and shows the name ("Cards go to …"). Typing an email or ID still works.

### Engines

- Gemini CLI is replaced by Google's Antigravity CLI (`agy`), run in its plan mode. Like Gemini before, it has no OS
  sandbox, so it comments but does not approve unless you turn that on. Settings that chose Gemini (default, backup,
  per-repository) now choose Antigravity; turning approval on has to be done again, since it was given for another
  program.
- Antigravity really runs in its read-only plan mode now: it had been started with `--disable-slash-commands`, which
  makes it ignore `--mode plan`. It is told to review in one turn without subagents; when it still ends its turn
  without a verdict (it started a subagent and said it was waiting for it), it is asked for the verdict once in the
  same conversation, instead of the review going to the backup engine. The error names what it replied.
- New engine: Kimi Code (`kimi`), Moonshot's CLI, given only the read-only `Read`, `Grep` and `Glob` tools. Its model
  is an alias from Kimi Code's own config (empty = its default).
- The backup engine now takes over whenever the chosen engine fails, whatever the error (a timeout, an answer that is
  not a verdict, a crash), not only when it is out of quota, signed out or not installed. A review you stop on
  purpose (approving directly) does not go to it.
- Claude Code out of its 5-hour or weekly limit ("You've hit your 5-hour limit · resets 4pm") is recognised again:
  with no backup engine set, Nod waits until the reset time instead of failing twice within minutes.

### Reviews

- A review that found nothing says what the change does and what was checked ("switches to the table's own
  vertical scroll; checked that …"), instead of only "no issues found".
- The OpenAI-compatible API engine is no longer limited to the diff it is sent: the model gets read-only tools on the
  PR's checkout (`get_diff`, `read_file`, `list_dir`, `search`; Nod runs them, nothing is executed) and reads the
  code it needs. An endpoint without tool support still gets the diff alone.
- A diff too big for one message is no longer cut in the middle of a file: whole files go in, lock files and other
  low-value files last, and the rest is listed for the model to fetch. A review that never saw a changed file's diff
  does not approve, and its comment lists those files for a person to check.
- The size setting is gone (`review.api.max_diff_kb`, "Send at most this much per request"): the engine finds out
  how much the model takes. It starts by sending the whole change; a request refused as too long, or one a local
  Ollama cut silently (it counts far fewer prompt tokens than were sent), is sent again smaller, and the next review
  of that model starts with what was learned. For a model already loaded in Ollama, the context it was loaded with is
  read first. When the conversation outgrows the model, the oldest code the model read leaves it first, then the
  oldest diffs (a diff that left is no longer counted as seen). A review is limited only by its time
  (`review.timeout_min`), not by rounds or bytes.

## [0.1.1] - 2026-11-25

### Reviews

- A PR whose comments went up while CI ran, and that got a new commit before the approval, no longer sits as
  "Outdated": the new commit is reviewed on the next poll. GitHub had dropped the review request when the comments
  went up, so nothing brought it back until someone asked again.
- Issues still open from an earlier review (or raised in the discussion) are no longer commented again on their
  lines with every new commit: the review lists them once, folded ("13 raised before and still open"), and only new
  issues get line comments. One that still blocks the approval stays in the open list, marked "raised before".
- While CI runs, the early review is headed "no blocking issues; approves once CI passes" instead of "not approved",
  and a review with nothing to say posts nothing early: just the approval after CI.
- "Approved by an earlier approval" now means your own approval still stands on GitHub. When a new commit dismissed
  it, someone else's approval no longer makes Nod say the PR is approved by you.
- A PR you approved directly, without Nod approving it, shows "Approved directly" after it is merged.

### Engines and connections

- When the review engine is signed out (such as Claude Code's "OAuth session expired and could not be refreshed"),
  the backup engine takes over if one is set; otherwise the PR waits instead of failing, without using up attempts,
  and its card says in words how to sign in again. Nod tries again at least every half hour.
- The backup engine now also takes over from a signed-out or out-of-quota Codex or Gemini. Their real error line is
  read instead of the banner and echoed prompt at the start of the output.
- A dropped connection to the code host no longer sends a "whole round failed" notification: only one that lasts ten
  minutes does, saying that reviewing resumes by itself. Other failures (signed out, no access) are still told at once.

### Window, tray and notifications

- Overview opens with whether any PR is waiting for you, a chart of the last 7 days, and says what it means when a
  code host or engine in use is broken, such as "reviews go to the backup engine".
- Plugins checks the code hosts and engines in use when opened and marks a broken one; unused channels and engines
  are folded away. The engine's config directory says it can be left empty, and the check points out a home folder
  or a folder that does not exist.
- Settings lists the approval conditions as a checklist, including the ones an unconditional approval skips.
  Feishu / Lark recipients can be plain email addresses.
- First-run setup starts with a GitHub sign-in button and checks the connection right after.
- Desktop notifications for a review that was not approved say "Not approved" and give the reasons instead of the
  summary. The tray's latest reviews say how each one ended in words instead of ✓ / • / ✕ marks.
- Closing the manual review dialog with × no longer shows "[object PointerEvent] added to the queue".

## [0.1.0] - 2026-11-19

First public release: a desktop app.

- Watches GitHub for pull requests that request **your** review (every 30 s) and reviews them with Claude Code in a
  read-only sandbox (`--restricted`, `Read`/`Grep`/`Glob` only, credentials stripped from the environment).
- Approves only when fixed rules pass; otherwise posts one review with inline comments and the blocking reasons.
- Re-reviews when new commits arrive; dismisses its own earlier approval if a later commit has problems.
- Lives in the system tray (status dot: reviewing, paused, needs attention; pause, resume, quit); starts at sign-in.
- Window: first-run setup with a health check whose *Fix* buttons point at the missing piece;
  recent reviews with verdicts and findings; **Review** a PR someone sent you by link; every setting, applied on save.
- Problems are explained in plain words in the window and tray, with a fix button; a single network hiccup does not
  raise an alarm.
- Notifications: desktop notifications that open the PR when clicked; Feishu/Lark interactive cards updated in place,
  with an *Approve now* button over a long connection (no public URL); generic signed webhook; or none.
- Chinese and English for the window, review comments, notifications and documentation.
- Plugins everywhere:
  - code hosts: GitHub (incl. Enterprise), Gitee, Gitea / Forgejo; several accounts at once;
  - review engines: Claude Code, OpenAI Codex CLI, Gemini CLI, any OpenAI-compatible API; a default plus
    per-repository rules;
  - notification channels: desktop, Feishu/Lark, DingTalk, WeCom, Slack, webhook; several at once;
  - third-party plugins: a program plus `plugin.toml`, JSON-RPC 2.0 over stdio (docs/plugins.md).
- Tokens and secrets are kept in the system keychain.
- Window redesigned (docs/design.md): Overview, Reviews with search and a detail pane, Plugins, Settings, light and
  dark themes; the tray menu lists the latest reviews.
- Installers: Windows (NSIS, per user), macOS (DMG, arm64 and x64), Linux (AppImage and deb). About 8 MB of memory
  while in the tray; the window's web view is released when the window is closed.
- Upgrading from the command-line previews: their background service is removed on first start and replaced by
  start-at-sign-in; settings and review history carry over. pr-autoreview settings can be imported during setup.

### More in this release

- *Approve now* in the Reviews detail pane (two clicks), like the Feishu card's button: approves exactly the commit
  shown, as you; a newer push, your own PR or a closed one is refused, with the reason on the record.
- *Review again* in the Reviews detail pane for any open PR that is not being reviewed: the current commit is
  reviewed from scratch and its outcome posted again, whatever happened before (not only after a failure).
- *Withdraw approval* in the Reviews detail pane (two clicks): dismisses the approvals Nod gave on the PR (its own and
  *Approve now*), so it can no longer be merged on them. Approvals given on GitHub itself are left alone.
- A record whose earlier approval (Nod's or yours) still counts on GitHub shows *Approved*; the overview flags it
  when the latest commit did not pass.
- Always approve (`[[approve.always]]` rules, Settings → Review; each a repository, an author, or both, which must
  then both match): matching PRs are approved
  whenever you are asked, whatever the review finds, without waiting for CI and even if the review fails; the
  findings are still posted as comments. Your own PRs, drafts and closed PRs are still never approved.
- An approval says why ("every approval rule passed" or "on the always-approve list"); the review signature no
  longer lists the rules, which was incomplete. Settings spell out every approval rule.
- Robot webhook addresses are shown as you type them (still kept in the keychain once saved); other secrets have an
  eye to show what was typed.
- A PR merged or closed before a new commit's verdict could go up says so ("merged before posting", with the
  reason), and its review link is labelled as the last review, instead of a bare "not posted".
- Overview flags every open PR that was only commented on, with the reason it was not approved, not only those with a
  high-severity issue.
- Updates: Nod checks GitHub for a newer release at start and every 6 hours and offers it in the window and the tray
  menu; one click downloads it, checks its signature and restarts into it. The deb package is updated by hand.
- Comments go up as soon as the review is done; the approval follows as a review of its own once CI passes (before,
  both waited for CI together). If CI fails, a short review says why it was not approved. *Approve directly* posts
  the findings with the approval when they are not on GitHub yet, instead of dropping them.
- No CI: the wait for checks to appear counts from when Nod first saw the commit, and is skipped in repositories
  whose earlier PRs never had CI. The card says until when it waits.
- Settings: one *Review* tab with two rule sets: *which PRs to review* (repositories, and now authors:
  `scope.authors` / `scope.exclude_authors`) and *auto-approve*, an on/off on top of the comments with its own
  repository and author lists and the CI waits.
- GitHub signs in with an OAuth device-flow login from the GitHub plugin page (the way the GitHub CLI does); `gh`
  is no longer needed or used. A personal access token can be entered instead of signing in. GitHub Enterprise
  accounts can set their own OAuth App's client ID.
- **Review** (Reviews and Overview pages) is one real review of a PR someone sent you directly, under the usual
  approval rules; *Track* and *Dry run* are gone. Pasted links are recognized with surrounding spaces, inside a
  sentence, or ending in `/files`, `/changes`, `/commits/…`, and the review starts at once.
- Overview: one list of the latest reviews, newest first; the ones that need you are flagged in place.
- Small brand tiles use a solid fill so they stay legible at 18 px.
- When a review engine is out of quota or rate limited, Nod waits and tries again by itself (at the reset time the
  engine gives, else after 15 minutes, doubling up to 6 hours) instead of giving up after two quick tries; these
  waits do not use up `max_attempts`, and you are told once. Other errors wait a minute before the retry.
- Fallback engine (`review.fallback`, Plugins → engine → *Make fallback*): reviews instead when the chosen engine is
  out of quota, signed out or not installed.
- *Review again* on a failed or waiting review, and pasting the link of a failed PR into **Review**, starts it over;
  before, the same commit was never reviewed again.
- Webhook recognises chat and push apps and sends in their format: Feishu / Lark, DingTalk, WeCom, Slack, Discord,
  Microsoft Teams, Google Chat, Telegram, Bark, Server酱, ntfy. New channel: Feishu / Lark group bot.
- Review signature: turn the note at the end of each review off, or write your own (Settings → Review; `{engine}`
  names the engine). The default note now names the engine that actually reviewed instead of always saying Claude.
- A PR merged or closed while waiting for CI no longer claims it was not approved because CI was still running.
