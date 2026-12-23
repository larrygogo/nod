# Connecting code hosts

[简体中文](forges.zh-CN.md)

GitHub: click **Sign in to GitHub** on the GitHub plugin page. Nod shows a one-time code and opens GitHub; paste the code and authorize. Nod acts as you and reaches the repositories you can reach. If an organization restricts third-party apps, request access for Nod on the authorization page (or later under Settings → Applications) and an owner approves it once. GitHub Enterprise: register an OAuth App with Device Flow on your instance and fill in its Client ID on the same page. GitLab, Gitee and Gitea / Forgejo need an access token,
which Nod saves in the system keychain when available.

In Nod, go to *Plugins → Code hosts → Add account*, pick the platform, enter the token (and the address for
Gitea), and click *Self-test*. Connect as many accounts as you like, e.g. your company's Gitee and your personal
GitHub.

## Recovering submitted reviews

On GitHub, Gitea and Forgejo, Nod adds a random marker in an HTML comment to the review body. Before sending a review, Nod saves a local delivery record. If the reply is lost, Nod checks the account, pull request, commit, marker and review state. Reviewing the same revision again does not automatically repeat a confirmed submission of the same kind. Early comments while CI runs and the final decision have separate records.

If Nod reports unconfirmed delivery, check the review history on the host. Some instances remove markers, omit commit IDs or restrict access to reviews. Nod stops resending when it cannot verify the outcome. For recognized GitHub line errors, Nod moves inline findings into the review body. When GitHub explicitly rejects approval, an automatic review can fall back to a comment. Nod records the comment as the outcome.

GitLab and Gitee accept approvals, inline comments and summaries in separate requests. Nod saves a receipt for each one. If the host accepts the approval and explicitly rejects the summary, Nod retries only the summary after restart. After a timeout or server error, Nod looks for a matching comment by the same account with the original commit and hidden marker. An empty list leaves the request unconfirmed. It never triggers a resend by itself.

If the review history shows “Approved, some comments or the summary are unconfirmed”, the approval is already in effect. Check the host for missing comments. Nod stops completing the original review if the commit, target branch, merge base or review text changes. On GitLab, Nod only attempts to withdraw approvals it can identify as its own. Gitee requires a repository administrator to reset approvals.

When automatic checks stop, open the PR in Reviews and check the commit ID. **Recheck and resume** checks receipts and eligibility again and may submit a known missing comment or approval. If you have already handled the issue on the host, choose **Mark as handled**. This stops retries for that delivery, keeps existing receipts and leaves the host unchanged. Unconfirmed requests remain unconfirmed.

## GitLab.com and self-managed GitLab

1. Create a [personal access token](https://docs.gitlab.com/user/profile/personal_access_tokens/) with the **api** scope and an expiration date. This scope lets Nod fetch code, comment and approve merge requests as you.
2. In *Plugins → Code hosts*, add a GitLab account with a unique ID such as `gitlab-work`. Leave the address empty for GitLab.com. For a self-managed instance, enter the web root including any mount path, for example `https://code.example.org/gitlab`. Omit `/api/v4`.
3. Paste the token, run *Self-test*, verify your username and save. The test checks your identity. GitLab controls access to each project.

Nod finds open merge requests (MRs) that list you as a reviewer. In *Reviews*, paste a link such as `https://gitlab.com/group/sub/project/-/merge_requests/42` or enter `group/sub/project!42`. The short form uses the first enabled GitLab account. Use a full link to select an instance. Scope and approval rules take paths like `group/sub/project` or `group/sub/*`.

Nod checks the MR pipeline and posts inline discussions and a summary. Findings without a valid line position go in the summary. Approvals include the reviewed head SHA. Projects that require re-authentication need manual approval in GitLab. Nod checks the account and approval timestamp before withdrawing a vote. If it cannot verify them, withdraw the approval in GitLab. See the [GitLab approvals API](https://docs.gitlab.com/api/merge_request_approvals/).

## Gitee

1. On gitee.com: *Settings → Security → Personal access tokens* → generate a token.
2. Scopes: **user_info**, **projects**, **pull_requests**.
3. In Nod, paste the token; leave the address empty for gitee.com.

Nod then:

- finds open pull requests that list you among the **reviewers** (审查人员). Gitee has no cross-repository search
  for review requests, so Nod lists the repositories you can access (up to 500, refreshed every ten minutes)
  and asks each one. Limiting *What to review* in Settings saves requests and makes each check faster;
- posts inline comments and a summary comment. If Gitee does not accept a line, that finding is posted as a regular
  comment naming the file and line instead of being lost;
- **approves** (审查通过) when every rule passes.

Two limits:

- **An approval cannot be withdrawn.** Gitee does not let a reviewer undo it; only an administrator can reset reviews.
  If a later commit has problems, Nod cannot dismiss its earlier approval, and the notification says the old
  approval still stands. If that worries you, allow auto-approval only for some repositories (*Settings →
  Auto-approve*).
- CI state comes from the commit's check runs; a repository without checks counts as having no CI.

Gitee's API takes the token as an `access_token` parameter; Nod removes it from every error message and log
line.

## Gitea / Forgejo (incl. Codeberg)

1. *Settings → Applications → Manage access tokens* → generate a token.
2. Scopes: **read:user**, **write:repository**, **write:issue**.
3. In Nod enter the instance address (e.g. `https://codeberg.org`) and the token.

Nod finds pull requests that request your review (Gitea 1.19 or later) and posts one review with event
APPROVED or COMMENT. It tries to dismiss its own approval if a later commit has problems; Gitea only lets repository administrators do
that, and without that right the notification says the old approval still stands. CI state comes from the commit
status.

## Troubleshooting

- **Self-test says 401 or 403**: the token is wrong, expired or missing a scope.
- **Self-test cannot connect**: check that the address starts with `https://` and opens in a browser, and check the
  proxy.
- **The PR is found but the checkout fails**: the token must be able to read the repository. For the checkout, the
  token reaches git only through its environment, never on a command line or in the repository's config.
- **Gitee checks are slow**: you can access many repositories. List the ones to review under *What to review*, e.g.
  `my-org/*`.
