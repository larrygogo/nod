# Nod

[简体中文](README.md) · **English**

**Your personal code-review agent.** When someone requests your review on GitHub, GitLab, Gitee or Gitea, Nod reviews
the pull request or merge request on your own computer with the AI you choose (Claude Code, Codex, Antigravity, Kimi Code, or any OpenAI-compatible
model), approves only when **your rules** allow it, and lets you know.

It is a desktop app that lives in the system tray. Set it up once; from then on, when you are asked to review, it
checks the PR out locally, has the AI review it read-only, and posts the result to the code host **as you**: real
problems become inline comments, and it approves only when fixed rules say the change is clean. You hear about it
through a desktop notification, a Feishu/Lark card (with an *Approve now* button), DingTalk, WeCom, Slack or a webhook.

Code hosts, review engines and notification channels are all **plugins** you can combine; third parties can add new
ones without changing Nod — see [docs/plugins.md](docs/plugins.md).

- **Runs on your machine** with your own AI subscription and code-host accounts. Nothing to change in your
  repositories, no app to install on the code host; tokens live in the system keychain.
- **You set the approval rules.** The review engine returns a structured verdict. Nod applies your rules to decide whether to approve the PR.
- **The reviewer is isolated.** Claude Code only gets `Read`, `Grep` and `Glob`; Codex runs in its read-only OS
  sandbox; Kimi Code only gets `Read`, `Grep` and `Glob`; the API engine runs nothing: Nod serves it read-only file tools confined to the checkout. None of them see your credentials. Engines without an OS sandbox
  (Antigravity) comment but do not approve by default.
- **No terminal needed.** Install, set up, browse reviews and pause from the window and tray. When you need to sign in
  to GitHub or Claude, the app opens a terminal with the command ready.

## How it works

```
code host (GitHub / GitLab / Gitee / Gitea: someone requests your review)
   │  within a minute: new review requests (GitHub: watched through the notification inbox)
   ▼
Nod (in the tray) ──► "reviewing" notification (Feishu card / webhook)
   │ checks the PR out into its own directory, prepares the diff and commit list
   ▼
review engine: Claude Code / Codex / Antigravity / Kimi Code / API   (read-only, structured JSON verdict)
   │
   ▼
fixed rules ──► APPROVE: no high-severity issue, no medium issue introduced by the PR,
   │                     reviewer recommends approval, CI not failing, not your own PR, not a draft
   └──────────► COMMENT: everything else (inline comments plus the reasons it was not approved)
   ▼
review posted as you  +  notifications (desktop, Feishu, DingTalk, WeCom, Slack, webhook)
```

Nod reviews a PR again after a push or a change of target branch. If the target advances while CI runs, Nod checks the merge base and reviews the PR again if its diff changed. If Nod approved an earlier commit and a
later one has problems, it tries to dismiss its own approval. See [code host limitations](docs/forges.md).

### Choose a review mode

Choose **Daily**, **Deep** or **Strict** in **Settings → Reviewing**. Only the default mode, recheck policy and caller checks change. Review the differences or restore those three saved choices without discarding other edits. Expand **Review policy and repositories** for individual options. The first matching repository rule wins.

Under **Model assignments**, choose a preferred model for each role or keep automatic selection. Planning and specialized checks use enabled API models. Unavailable preferences fall back to the eligible pool. Dual reviews keep two independent model assignments and ignore child-role preferences.

When a discussion changes mid-review, Nod can reuse a validated initial plan from the same run to review the latest discussion. If required coverage is already incomplete, Nod skips the repeat review, keeps results local and holds automatic approval.

| Mode | What runs |
|---|---|
| Single agent | The existing reviewer, with no planning requests. |
| Smart | A team starts at 20 effective files, 800 lines added or removed, or 3 modules. Migrations, public interface changes and two or more distinct required checks also trigger a team. You can adjust the thresholds. Lock files still get reviewed. |
| Multi-agent | A lead proposes tasks. Nod checks file scopes and dependencies, fills coverage gaps and runs independent tasks in parallel. The lead can request extra checks or summarize the evidence. Review details show each task’s engine, model, request count and status. |

An enabled API model receives the PR title, commit ID, file list and evidence needed for the lead summary. Reviewers have separate contexts and share the read-only checkout. Incomplete required tasks hold approval and preserve available findings. Smart can use a fixed plan and records why. Extra calls can cost more. The lead cannot approve a PR.

For a single file, Nod assigns work directly and keeps the lead summary. The lead checks potential approval blockers involving test failures or dependency behavior against counterexamples and the original evidence. Disputed or unsupported findings keep the review local. Once an API task receives all assigned diffs, it gets up to 10 more tool rounds to check context before Nod asks for a verdict.

If both reviewers agree a previous issue is gone but disagree between fixed and invalid, Nod counts it once as fixed and keeps both explanations. For disagreements about attribution or whether the issue remains open, the multi-agent lead receives both accounts and nearby added lines. It can request a focused check within budget. It must cite a matching line to select an existing conclusion. Unresolved disputes stay local and that round closes no previous issues.

When a dispute is the only hold, a matching **Always approve** rule still casts a vote with a short notice and keeps the findings local. Other PRs show **Evidence needs review**. On a first review, resolved discussion threads do not count as previous Nod issues.

**Two full reviews** is a separate recheck policy. Single agent runs two sequential reviews. A team can split the first review across tasks while a second model reviews the whole diff independently. Both routes need complete coverage and distinct reported model IDs, even with Always approve. The second model checks risky changes without an extra targeted pass. Smart, Multi-agent and Two full reviews use the full patch.

### Requirements, standards and rule checks

Under **Settings → Reviewing → Specialized checks**, add an account and exact repository. See the [example configuration](examples/config.example.toml). All checks default to off. Set an ID, source, revision and text for each clause. A blank PR number applies to the whole repository. Source labels are for reference only. Nod does not fetch links. PR descriptions and discussion are claims to verify.

| Mode | Effect |
|---|---|
| Observe | Counts applicable clauses or matches locally. No extra model call, public comment or approval effect. |
| Formal | An independent API context checks evidence. Valid findings enter the review. Missing optional evidence appears in the details. |
| Required | Missing applicable requirements or standards, incomplete required evidence or task failure holds automatic approval, including Always approve. Make sure each PR has applicable criteria before requiring them. |

Built-in checks cover SQL and storage, concurrency, payments, compatibility, reliability and UI interactions. Custom rules match literal text in additions, removals or path suffixes. A match triggers investigation. Standards findings are limited to low severity. Assertions and counterexamples come from static inspection. Nod does not run PR tests.

Before saving, open **Try rules locally**. Enter a sample path and prefix each changed line with `+` or `-`. The preview shows each matching rule, its current mode and its first match, including disabled rules. It never saves the sample, opens files or calls a model.

Formal and required checks share one extra task. Applicable clauses, relevant patches and excerpts from the PR description and discussion go to an enabled API model. Extra charges may apply. Each request supports up to 32 checks, 96 KiB of patches and 160 KiB of combined input. Oversized inputs are reported as gaps. Exported settings include clauses. Keep credentials out.

Use **Give feedback** to mark a finding as confirmed, a false positive, reported fixed, allowed by design or uncertain. Feedback remains local, can be undone and leaves remote votes and comments untouched. Optionally enable Feishu card feedback for the first three findings or confirm a fresh review of the current commit.

With **Use approved hints** enabled, a false positive or allowed case on an added line in a complete review can become a hint after a separate decision with evidence. Hints apply for up to 90 days to the same account, repository, applicable clauses, path and file patch. Revoke them in settings. Repeated false positives prompt manual review without suppressing findings.

### Linked PR review

Open **Review → Linked PR review**, select an account and enter two or three PR or MR links, one per line. Put the producer first, then its consumers. Enter 1–12 fields such as `amount, status`. Check the commits and target branches in the preview before starting. Each member runs a complete review and may incur model fees.

**Linked reviews post comments only**, including on repositories with Always approve enabled. Each reviewer sees its own repository. Nod compares simple, unambiguous TypeScript, TSX and Rust field declarations in the patches locally. Details show shared required criteria, evidence locations, types and deployment order per field. Public compatibility notes mention only fields present in that repository.

If both the API and SDK change `amount` from a number to a string, the new versions agree but a rolling update can still break the old client or server. Nod flags the need for a bridge version. Verify runtime behavior and custom serialization separately.

Missing or ambiguous evidence holds the group locally. A change to a member, its target or access invalidates the previous result. Use **Review group again** on a member to preview the updated group. **Unlink group** resumes independent review rules. Existing comments and manual actions remain in place.

### Review coverage

Reviewing the same commit again or following a partial verdict triggers a full review. When the target branch and merge base match, Nod still checks each outstanding issue. A partial review can add issues. Closing an issue requires a complete review with evidence of a fix or a false positive.

Nod checks the patch against Git’s independent list of changed files. The API engine tracks the diff ranges delivered to the model. Command-line engines and external reviewers must return the current read markers for each file and long section. This helps detect skipped sections. It cannot establish whether the model understood the changes.

Static review can list checks for CI or a person, such as SDK behavior, build artifacts or a device flow. These verification notes do not count as findings or block automatic approval on their own. Missing code coverage or essential static evidence still holds publication and approval.

When a complete first pass recommends approval with no blocking issues, Nod checks additions for specific risks involving retried writes, deduplication keys, missing measurements, state counts and hover or keyboard focus. By default Nod opens a fresh review with the same engine and model settings. It omits the first verdict and asks for a concrete input, outcome or guard tied to a line in the selected diff. Enable **Check removed guards** under **Settings → Reviewing → Review policy and repositories** to check removed query filters, row limits, locks and idempotency checks. A match only prompts investigation.

**Different model** uses enabled models and compares the IDs reported in API responses or Claude Code usage. Map deployment aliases to a common ID in `model_aliases`. Missing IDs, overlapping identities, rechecks over the limit or incomplete required evidence hold automatic approval, including *Always approve* rules. When no risk matches, Nod skips the second model.

**Caller checks** are off by default. Start with **Local scan only** to see candidate calls. Name matching covers common Rust, Go, Python and JS/TS declarations. For scripts with a sh or Bash shebang, Nod also looks for the script path in CI workflows, build configuration and other scripts. Dynamic calls, aliases and references outside the repository may be missed.

Preload and required modes send candidate calls first and use any space left for code around changes. This can increase costs. Extra source is limited to 24 KiB. To fit more calls, Nod can reduce the surrounding context to as little as one line on each side and shows the adjustment in review details. The full patch still gets reviewed when no declarations or calls apply. Required mode holds automatic approval if the scan is truncated, required source is unavailable or too large, or delivery receipts are missing.

The extra pass uses at most three files and 64 KiB of patch data. Nod checks Rust source files for test modules and functions so that test code does not trigger a recheck. The initial review still covers the full change.

Each review has 25 minutes by default. The initial pass, targeted recheck, discussion updates and automatic retries share one deadline. Switching models or restarting Nod keeps the remaining time. A recheck can use up to 300 seconds. If the first pass takes 23 minutes, the recheck gets two minutes. With less than 15 seconds left, Nod asks for a manual check. Waiting for CI and publishing have separate timers.

Set a request limit under **Settings → Reviewing → Resources and concurrency**. Review details show request usage and task attempts. Each model API request (including retries), CLI launch or review plugin call counts once. Nod cannot count calls made inside a CLI or plugin. Check your provider's bill for actual charges.

Multi-agent tasks take turns across PRs. When summaries and ordinary tasks are both waiting, the scheduler alternates between the two. A queued task is waiting for a slot. This time counts toward the review deadline. When the discussion changes, Nod reuses tasks that found nothing and repeats only those that reported or closed an issue. If less than 15 seconds or half the time those tasks first took remains, Nod keeps the initial findings locally for manual review. Findings retained after a timeout cannot trigger posting, approval or resolution of earlier issues.

When a push supersedes a queued or running review, Nod stops the obsolete work and waits for the latest head to remain stable for 60 seconds. The next poll checks the head before dispatch. First reviews and explicit review requests can start immediately.

After a restart, Nod checks the revision, patch, discussion and effective review policy for this repository before reusing a verified result. Changes to appearance, parallelism or unrelated repository rules preserve completed work. Interrupted requests still count. If time or requests run out before the review finishes, Nod holds automatic approval. Choose **Review again** to start a new run.

An interrupted first response or repeated HTTP 502, 503 or 504 errors after the short retries can trigger one more attempt for an API task. If time permits, Nod discards any incomplete response, waits 12 seconds and resends the current request. This happens at most once per conversation and counts against the same request limit and deadline.

If the model service is still down during a multi-agent or dual-model review, Nod keeps the finished tasks. A dual-model review moves the whole affected pass to another enabled model, and the two passes always use different models. When no other model is available, or the pass has already reported an issue, Nod pauses for one to five minutes and then resumes the unfinished tasks. Waiting does not use up attempts but counts toward the deadline. If too little time remains, Nod keeps the results and holds automatic approval.

If Nod's version, the review policy or the PR content changes during a review, the old results are discarded and Nod starts a new review. After three new starts for one commit within an hour, Nod stops and asks for a manual check. Linked reviews, and reviews during which dry run was switched on or off, still need **Review again**.

When Git only reports a binary change, Nod lists files that need human review and saves findings about the remaining code locally. It withholds automatic approval and excludes the incomplete round from incremental review. PRs containing only opaque changes go directly to manual review without a model call.

## Requirements

| | |
|---|---|
| A code host | GitHub: click *Sign in to GitHub* on the GitHub plugin page; GitLab / Gitee / Gitea: an access token, see [docs/forges.md](docs/forges.md) |
| A review engine (any one) | [Claude Code](https://claude.com/claude-code), [Codex CLI](https://developers.openai.com/codex/cli), [Antigravity CLI](https://antigravity.google/docs/cli) or [Kimi Code](https://moonshotai.github.io/kimi-code/), signed in; or an OpenAI-compatible endpoint and key (a local Ollama works) |
| git | installed |
| Windows 10 1809+, macOS 12+, or Linux with a desktop | the Linux tray needs AppIndicator support (on GNOME, the AppIndicator extension) |

## Install

> **No release has been published yet.** Until then, build from source (see *Contributing*).

Download the installer for your platform from [Releases](https://github.com/larrygogo/nod/releases):

| Platform | File |
|---|---|
| Windows | `nod_x.y.z_x64-setup.exe` (installs for the current user, no admin rights needed) |
| macOS (Apple silicon / Intel) | `nod_x.y.z_aarch64.dmg` / `nod_x.y.z_x64.dmg` |
| Linux | `nod_x.y.z_amd64.AppImage`, or the `.deb` (Debian, Ubuntu) |

The installers are not code-signed yet, so the first launch shows a warning:

- **Windows**: when SmartScreen says "Windows protected your PC", click *More info* → *Run anyway*.
- **macOS**: in *System Settings → Privacy & Security*, click *Open Anyway*.

### First launch

Setup has three steps:

1. **Code host**: GitHub, GitLab, Gitee or Gitea; enter the sign-in details and click *Check*.
2. **Review engine**: pick the default and click *Check* (one real call). Anything that fails has a *Fix* button:
   sign-ins open a terminal with the command ready, missing tools open the download page.
3. **Notifications**: pick any number of channels and send each a test. *Start when I sign in* is on by default.

Then Nod stays in the tray and gets to work. Closing the window does not stop reviewing; use *Pause reviewing*
or *Quit* in the tray menu.

### Upgrading from the command-line edition

If you used the command-line edition of Nod (the 0.1 previews), the app removes the background service it
registered (Windows Task Scheduler, macOS launchd, Linux systemd user unit) on first start, turns on *Start when I
sign in* in its place, and keeps using your settings and review history. A GitHub + Claude Code configuration works as
it is; plain-text secrets in it move to the system keychain the next time you save. You can delete the old program files by hand (`%LOCALAPPDATA%\Programs\Nod` on
Windows, `~/.local/share/Nod` on macOS and Linux).

If you used pr-autoreview, the first setup step offers *Import old settings*: settings, review history and the
repository cache are moved over.

### Uninstall

Quit from the tray menu, then uninstall the usual way (Windows *Settings → Apps*, drag the app to the Trash on macOS,
delete the AppImage or `apt remove Nod` on Linux). *Settings → Files* opens the config and data folders if you
want to delete them too.

## Using it

- **Tray**: no dot means waiting for review requests; green, reviewing; amber, paused; red, needs attention. The menu
  lists the five latest reviews; click one to open it.
- **Overview**: answers "is it working?" first, with the fix next to any problem; today's numbers, reviews worth a
  look, the latest reviews.
- **Reviews**: search and filter; the detail pane shows the verdict, why it was not approved, and the findings.
  *Review a PR by hand* runs a dry run (a real review that writes nothing) or tracks a PR nobody asked you about.
- **Plugins** lets you configure and test code hosts, review engines and notification channels. You can assign
  weights to multiple models per engine. Nod picks a model by weight and tries another if it fails. You can also
  choose which engine to try first for a repository.
  Click **Test** next to a model to send it a short request and see the elapsed time or an error. You can test
  before saving your settings or enabling the model. A test may use model quota and never starts a PR review.
- **Settings**: language, light or dark theme, start at sign-in, approval rules, scope, timeouts. Saving restarts
  reviewing with the new settings right away.

### Connect a relay that requires the native Gemini API

If a relay requests the native protocol and lists `GET /v1beta/models`, open its engine under **Plugins**.
For an HTTPS relay with a saved key and a URL ending in `/v1`, check the displayed address and click
**Switch to /v1beta and reuse key**. Nod switches the entire engine to Google GenAI, keeps your models
and weights, and refreshes the model list. Click **Test** next to a model. Once it succeeds, save your
settings and rerun any incomplete reviews.

For manual setup, choose Google GenAI and enter a base URL such as `https://relay.example/team/v1beta`,
keeping any path prefix your relay requires. Nod uses a Bearer token for these relays and
`x-goog-api-key` for Google's own API. If you edited just the `/v1` suffix of the same HTTPS relay
to `/v1beta`, click **Reuse this relay’s /v1 key and sync models**. Other address changes require
entering the key again.

### Compare engines and models

In **Overview**, expand an engine to compare individual models. Hover over a rate to see the counts behind it.
After changing models or weights, reset the comparison for one model, one engine or all engines. You can restore
the full history at any time.

Nod 0.1.5 also shows token usage. Hover over a total to see the input and output counts.
The cache percentage shows how much input came from the prompt cache when the provider reports it.
`≥` marks a partial total. Only rounds with both input and output counts contribute to the average.

## Configuration

Everything is editable in Settings. Settings and review records are kept in a local database (`nod.db` in the data
folder: Windows `%LOCALAPPDATA%\nod`, macOS `~/Library/Application Support/nod/data`, Linux `~/.local/state/nod`);
secrets stay in the system keychain. **Export settings** and **Import settings** in Settings write and read the same
options as a TOML file, to keep a copy or move them to another machine. A `config.toml` from an earlier version is read
in on the first start and kept as `config.toml.bak`. Every option is described in
[examples/config.example.toml](examples/config.example.toml); the common ones:

| Option | Default | |
|---|---|---|
| `language` | `zh-CN` | `zh-CN` or `en`: window, review comments and notifications |
| `scope.repos` / `scope.exclude_repos` | all | which repositories to review: `owner/repo`, `owner/*` (an organisation), `@me/*` (your own) |
| `scope.team_requests` | `false` | also review PRs that request a team you belong to |
| `approve.mode` | `auto` | `auto` (approve when every rule passes) or `never` (comment only) |
| `approve.repos` / `approve.authors` | all | auto-approve only in these repositories / for these authors (e.g. `dependabot[bot]`) |
| `approve.exclude_repos` / `exclude_authors` | | never auto-approve these |
| `review.targeted_recheck` | `true` | **Settings → Reviewing → Review policy and repositories → Recheck policy**. This can incur additional model charges. |
| `review.orchestration.mode` | `single` | Choose `single`, `smart` or `multi`. See [example settings](examples/config.example.toml) for repository rules and thresholds. |
| `review.orchestration.max_children` | `6` | 1 to 32 tasks per pass including extensions. Two full reviews need at least 2. |
| `review.orchestration.parallel_per_pr` | `3` | 1 to 8 parallel tasks per PR, up to the task limit. |
| `review.orchestration.parallel_total` | `4` | 1 to 16 concurrent orchestration tasks per worker process. |
| `review.orchestration.max_replans` | `2` | 0 to 3 extension rounds. Planning, reviews and summaries share a deadline and request budget. |
| `review.orchestration.followup` | Inherit the legacy switch | Set `off`, `same_targeted`, `other_targeted` or `dual_full` to override the legacy switch. |
| `review.orchestration.deletion_checks` | `false` | Include removed guards in targeted rechecks. |
| `review.orchestration.callers` | `off` | Choose `off`, `observe` for a local scan, `on` to preload source or `required` for mandatory checks. |
| `review.orchestration.context_lines` | `20` | Include 1 to 100 lines on each side. Overlapping windows are merged. |
| `review.timeout_min` | `25` | Total minutes per review, including automatic retries and the wait between attempts. |
| `review.max_requests` | `0` | Maximum requests per review. Zero means unlimited. |
| `review.recheck_timeout_seconds` | `300` | Maximum recheck duration in seconds. The minimum setting is 15. The remaining review time also limits this duration. |
| `review.debug` | `false` | Enable **Review debug logging** in Settings → General and save. **Show log** locates `autoreview.log`. Filter `DEBUG` lines by PR or commit to inspect timings, API usage, retry reasons, tool outcomes and approval decisions. Windows also samples the review worker's private memory. |
| `review.progress_comment` | `false` | Enable under Settings → Reviewing. Nod posts the commit under review as a comment from your account on GitHub, GitLab, Gitee or Gitea. It updates that comment when the review ends or runs again. Dry runs skip this step. |
| `review.model` | Claude Code's default | e.g. a faster model for small repositories |
| `review.claude_config_dir` | | leave empty for the account you use in a terminal; only for another Claude account, its config directory (`CLAUDE_CONFIG_DIR`, normally `~/.claude`), not your home folder |
| `review.engines` | `["claude"]` | engines switched on: `claude`, `codex`, `antigravity`, `kimi`, `api`, `api:<id>` or `ext:<plugin>`. Each review draws one by weight (see `review.pool`); when it fails, the next takes over |
| `review.pool` | each engine's own model, weight 1 | several models of one engine in the draw, each with a weight, e.g. `claude = [{ model = "claude-opus-5-5", weight = 3 }, { model = "claude-sonnet-5-5", weight = 1 }]`; weight 0 sits out |
| `review.per_repo` | | another engine for some repositories, e.g. `[{ repo = "my-org/infra", engine = "codex" }]` |
| `[[forges]]` | one GitHub account | code-host accounts: `id`, `kind` (`github`, `gitlab`, `gitee`, `gitea`), `url`, `enabled` |
| `notify.channels` | | channels on at once: `system`, `feishu`, `dingtalk`, `wecom`, `slack`, `webhook` |

Example: review everything in an organisation except one repository, but auto-approve only Dependabot's PRs and PRs
in your own repositories:

```toml
[scope]
repos = ["my-org/*", "@me/*"]
exclude_repos = ["my-org/legacy"]

[approve]
authors = ["dependabot[bot]"]
```

*Approve now* on a Feishu card is your own action and is not limited by `[approve]`. The approve lists only **narrow**
auto-approval: the quality rules (no high-severity issue, CI not failing, …) always apply. The one exception is
`[[approve.always]]` rules in Settings. A rule can name a repository, an author, or both. Matching PRs bypass severity and CI checks. Unresolved disputes stay local. Detected gaps in coverage and changes of target still prevent automatic approval.

Tokens, app secrets, API keys and robot webhook addresses live in the system keychain, not in the file (only if the
keychain is unavailable do they stay in the file, and the app tells you). The Feishu and webhook secrets can also come
from the environment: `NOD_FEISHU_APP_SECRET`, `NOD_WEBHOOK_SECRET`.

## Notifications

- **Desktop notifications**: one when a review is posted, fails, or a whole round goes wrong; click it to open the PR
  or the review. The in-between stages (queued, reviewing) show in the window and tray only.
- **DingTalk / WeCom / Slack**: group robots with the same outcome messages (DingTalk signing supported).
- **Feishu / Lark**: one card per PR, updated in place, with PR state, CI, size, verdict and findings, and an
  *Approve now* button that stops a running review and approves the commit shown on the card. **Everyone needs their
  own Feishu app**, because the long connection hands each click to only one connected program. See
  [docs/feishu-setup.md](docs/feishu-setup.md).
- **Webhook**: a signed JSON `POST` on every change, for Slack/Teams workflows, n8n or your own service. See
  [docs/webhook.md](docs/webhook.md).
- **None**: results only on GitHub and in the window.

To add a code host, engine or channel, write an external plugin in any language ([docs/plugins.md](docs/plugins.md))
or implement its trait in the source ([CONTRIBUTING.md](CONTRIBUTING.md)).

## Security model

- Every engine runs read-only: Claude Code as `claude -p --restricted --tools Read,Grep,Glob --strict-mcp-config` with
  hooks disabled; Codex as `codex exec --sandbox read-only`; Antigravity as `agy --print --mode plan` (no OS sandbox, so it
  does not approve by default); Kimi Code as `kimi --prompt` with an agent definition that leaves it only `Read`, `Grep`
  and `Glob`; the API engine runs no program: Nod itself serves it four read-only tools (read a file, list a directory, search, fetch one file's diff) that stay inside the checkout and execute nothing. Environment variables that look like
  credentials are removed before an engine starts.
- PR descriptions, comments and repository files reach the model as data only; the prompt tells it to ignore
  instructions in them. Even a successful prompt injection cannot do anything: Nod posts reviews and approvals
  itself, after the fixed rules pass.
- The model's output must match a schema; anything else counts as a failed review, never as a pass.
- Tokens and secrets live in the system keychain; external plugins run in their own process without your
  credentials, and a crash or garbage output only fails that one call.
- Review text is scanned for credential patterns before it is posted.
- Symbolic links in a PR are checked out as plain files.
- *Approve now* only accepts clicks on the card sent to you, in your private chat with the bot.
- The window can call only the app's own handful of commands, and only http(s) links can be opened.

Details and known limits: [docs/security.md](docs/security.md). To report a vulnerability, see
[SECURITY.md](SECURITY.md).

## Troubleshooting

- **Asked to review, nothing happens**: look at the tray icon and the status bar at the top of the window; problems
  are explained there with a fix button. By default only requests to **you** personally count; to include teams,
  tick *Also when a team I am in is requested* in Settings, and check that *What to review* does not exclude the
  repository. The log is under *Settings → Files → Show log*.
- **"Another Nod is already reviewing"**: the old command-line edition is still running. Quit Nod and
  open it again; it cleans up on start. If that does not help, end the old `nod.exe run` process in Task Manager.
- **claude not found on macOS / Linux**: the app reads PATH from your login shell when it starts. Install
  `claude` where your shell finds it, then quit and reopen the app, or set the full path of `claude` in
  Settings.
- **The Feishu button shows an error**: Nod must be running and not paused, and only one program may hold a
  Feishu app's long connection. See [docs/feishu-setup.md](docs/feishu-setup.md#troubleshooting).
- **Looks fine but was not approved**: the window, the card and the GitHub review all say which rule held it back,
  e.g. CI still running, or it is your own PR.

## Roadmap

- Automatic updates.
- More code hosts (Bitbucket, Azure DevOps) and channels — contributions welcome as external plugins.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE)
