//! User-facing strings in Chinese and English. `t(lang, key)` then `.replace("{x}", ..)` via `tf`.

pub const FORGE_ACCOUNT_FIX: (&str, &str) = (
    "检查此账号的平台类型、ID 和地址",
    "Check this account's type, ID and URL",
);

pub const UNKNOWN_ISSUER_FIX: (&str, &str) = (
    "请确认系统信任签发证书的根 CA，且服务器提供了完整的中间证书链。更新系统证书后请重启 Nod。",
    "Check that the system trusts the root CA and the server sends all intermediate certificates. Restart Nod after updating the system trust store.",
);

const TABLE: &[(&str, &str, &str)] = &[
    // severity
    ("sev.high", "高", "High"),
    ("sev.medium", "中", "Medium"),
    ("sev.low", "低", "Low"),
    ("sev.nit", "nit", "Nit"),
    ("sev_icon.high", "🔴 高", "🔴 High"),
    ("sev_icon.medium", "🟠 中", "🟠 Medium"),
    ("sev_icon.low", "🟡 低", "🟡 Low"),
    ("sev_icon.nit", "⚪ nit", "⚪ Nit"),
    // why the gate did not approve
    ("reason.unable", "审查未能完成：{detail}", "review could not finish: {detail}"),
    ("reason.high", "有高风险问题", "high-severity issue found"),
    ("reason.introduced_medium", "有 PR 引入的中风险问题", "medium-severity issue introduced by this PR"),
    ("reason.model_not_recommended", "审查结论不建议 approve", "reviewer did not recommend approval"),
    ("reason.ci_failed", "CI 失败", "CI failed"),
    ("reason.ci_pending", "CI 还没跑完", "CI still running"),
    ("reason.ci_none_wait", "还没有 CI 结果", "no CI result yet"),
    ("reason.ci_timeout", "等待 CI 超时", "CI wait timed out"),
    ("reason.closed_before_posting", "审完时 PR 已经合并或关闭，这次提交的结论没有发到 GitHub", "the PR was merged or closed before this commit's verdict could be posted"),
    ("reason.closed_while_waiting", "等 CI 期间 PR 已合并或关闭，没有再发评审", "the PR was merged or closed while waiting for CI; no review was posted"),
    ("reason.own_pr", "这是你自己的 PR，GitHub 不允许 approve", "this is your own PR; GitHub does not allow approving it"),
    ("reason.not_open", "PR 已关闭或还是草稿", "PR is not open or is a draft"),
    ("reason.approve_disabled", "「自动 approve」已关闭", "Auto-approve is turned off"),
    ("reason.approve_repo", "这个仓库不在自动 approve 名单里", "this repository is not on the auto-approve list"),
    ("reason.engine_no_approve", "这个审查引擎隔离较弱，按设置不自动 approve", "this review engine is not isolated enough to approve (see its settings)"),
    ("review.opaque", "有 {count} 个二进制文件或 Git 未展示内容的改动需要人工核对，涉及 {files}", "Manual review required for {count} binary or hidden diff(s): {files}"),
    ("review.plugin_coverage", "请更新审查插件。逐段审完 review-input.patch 后，将每段的 NOD-READ 标记值放入 coverage 字符串数组。详见 docs/plugins.md。", "Update the review plugin. After reviewing each section of review-input.patch, return its NOD-READ value in the coverage string array. See docs/plugins.md."),
    ("review.recheck_summary", "\n复核结果　{summary}", "\nRecheck — {summary}"),
    ("review.recheck_skipped", "本轮审查剩余时间不足 15 秒，未启动重点复核。", "The targeted recheck could not start with less than 15 seconds left in this review."),
    ("review.recheck_timeout", "重点复核在 {seconds} 秒内未完成。", "The targeted recheck did not finish within {seconds} seconds."),
    ("review.recheck_incomplete", "重点复核未取得可核实的证据。", "The targeted recheck did not provide verifiable evidence."),
    ("review.recheck_manual", "请人工核对 {files}。", "Please review {files} manually."),
    ("reason.unseen", "AI 没有看到部分文件的改动", "the AI did not see the changes of some files"),
    ("reason.linked", "关联 PR 联审仅发表评论", "Linked reviews only post comments"),
    ("reason.approval_rejected", "代码平台拒绝了批准，本次仅发表评论", "The host rejected approval. Only a comment was posted."),
    ("note.delivery_unknown", "无法确认评审是否已发布。为避免重复评论或批准，已停止重发，请在代码平台核对。", "Delivery is unconfirmed. Resending has stopped to prevent a duplicate comment or approval. Check the review on the code host."),
    ("note.delivery_previous", "这个版本已有对应的评审记录，请在代码平台核对，本次未重复发布。", "This revision already has a review record. Check the code host. No duplicate was sent."),
    ("note.delivery_partial", "批准已生效，部分评论或总结仍待确认。Nod 会核对回执，只补发确定缺失的内容。", "Approval is in effect. Some comments or the summary remain unconfirmed. Nod will check receipts and retry only known missing items."),
    ("note.delivery_handled", "你已将本次投递标为已处理。Nod 已停止补发，平台回执记录保持原样。", "You marked this delivery as handled. Nod stopped retries and kept the existing receipts."),
    ("review.deadline", "本轮审查已超时，已停止自动批准。", "This review reached its deadline. Automatic approval is on hold."),
    ("review.head_moved", "远端分支提交与平台返回的不一致，多次重试后仍无法拉取指定版本，请稍后重试或检查该 PR。", "The remote PR ref kept disagreeing with the host metadata after repeated retries. Try again later or inspect the PR."),
    ("review.discussion_unavailable", "暂时读不到 PR 评论。", "The PR comments cannot be read right now."),
    ("review.snapshot_changed", "评审输入或策略已变化，无法安全续审，请重新审查。", "The review inputs or policy changed. Start a new review."),
    ("review.request_limit", "无法为本轮分配更多模型请求，已停止自动批准。", "No more model requests can be reserved for this run. Automatic approval is on hold."),
    ("review.attempt_limit", "本轮任务已达到尝试次数上限，请重新审查。", "This task reached its attempt limit. Start a new review."),
    ("reason.approve_author", "这个作者不在自动 approve 名单里", "this author is not on the auto-approve list"),
    // PR progress comment
    ("progress.started", "👀 Nod 于 {at} 开始审查提交 `{sha}`。", "👀 Nod started reviewing commit `{sha}` at {at}."),
    ("progress.posted", "Nod 已发布提交 `{sha}` 的评审结果。", "Nod posted the review for commit `{sha}`."),
    ("progress.reviewed", "Nod 已完成对提交 `{sha}` 的审查。", "Nod finished reviewing commit `{sha}`."),
    ("progress.direct", "审查人已直接通过提交 `{sha}`。", "The reviewer approved commit `{sha}` directly."),
    ("progress.retry", "提交 `{sha}` 的审查已暂停，Nod 将自动重试。", "Review of commit `{sha}` paused. Nod will retry automatically."),
    ("progress.failed", "Nod 未能完成提交 `{sha}` 的评审。", "Nod could not complete the review for commit `{sha}`."),
    ("progress.stopped", "Nod 已停止审查提交 `{sha}`。", "Nod stopped reviewing commit `{sha}`."),
    // GitHub review body
    ("review.approve", "**结论：Approve。** {summary}", "**Verdict: Approve.** {summary}"),
    ("review.comment", "**结论：只评论，未 approve。** {summary}", "**Verdict: comments only, not approved.** {summary}"),
    ("review.blocked_by", "卡在：{reasons}", "Blocked by: {reasons}"),
    ("review.rules_passed", "approve 的规则全部通过。", "Every approval rule passed."),
    ("review.always", "按无条件 approve 名单 approve，审查意见仅供参考。", "Approved: on the always-approve list; the findings are for reference."),
    ("review.always_disputed", "已按无条件批准规则 approve。审查证据仍有争议，相关发现仅保留在本地，未关闭历史问题。", "Approved by an always-approve rule. Review evidence remains disputed. Findings stay local and earlier issues remain open."),
    ("review.always_failed", "**Approve。** 按无条件 approve 名单 approve；自动审查没有完成：{err}", "**Approve.** On the always-approve list; the automated review did not finish: {err}"),
    ("review.after_ci", "**结论：没有阻塞问题，CI 通过后 approve。** {summary}", "**Verdict: no blocking issues; Nod approves once CI passes.** {summary}"),
    ("review.approve_after_ci", "**CI 已通过，Approve。** 审查意见见上一条评审。", "**CI passed: Approve.** See the previous review for the findings."),
    ("review.no_approve_after_ci", "**未 approve。** 卡在：{reasons}", "**Not approved.** Blocked by: {reasons}"),
    ("review.direct_note", "_由本人直接通过。_", "_Approved directly by the reviewer._"),
    (
        "review.legend",
        "问题清单（🔴 高会阻塞 approve；🟠 中建议本 PR 修；🟡 低可排后；⚪ nit 顺手改）：",
        "Findings (🔴 High blocks approval; 🟠 Medium should be fixed in this PR; 🟡 Low can wait; ⚪ Nit is optional):",
    ),
    ("review.since", "只审了 `{sha}` 之后的新提交，上一轮的问题已重新核实。", "Reviewed the commits since `{sha}`; the earlier findings were checked again."),
    ("review.unseen", "**AI 没有看到这些文件的改动，需要人工看：** {files}", "**The AI did not see the changes of these files; a person has to look at them:** {files}"),
    ("review.unseen_minor", "尚未覆盖的低价值文件（lockfile、压缩产物、快照）：{files}", "Low-value files not yet covered (lock files, minified bundles, snapshots): {files}"),
    ("review.and_more", " 等，还有 {n} 个", " and {n} more"),
    ("review.pre_existing", "老问题 {n} 条：不是本 PR 引入的，不影响 approve", "{n} pre-existing issue(s): not introduced by this PR, they do not hold the approval"),
    ("review.old_mark", "[老问题]", "[pre-existing]"),
    ("card.old_tag", "老问题", "Pre-existing"),
    ("card.old_n", "老问题 {n}", "Pre-existing {n}"),
    ("card.no_new", "**没有本 PR 引入的问题**", "**No issues introduced by this PR**"),
    ("review.raised_mark", " · 之前提过", " · raised before"),
    ("review.raised_partial", " · 之前提过（部分修复）", " · raised before (partially fixed)"),
    ("review.raised_disputed", " · 之前提过（有异议）", " · raised before (disputed)"),
    ("review.partial_mark", " · 部分修复", " · partially fixed"),
    ("review.disputed_mark", " · 有异议", " · disputed"),
    ("review.still_open", "之前提过、仍未修的 {n} 条（不再逐行重发）", "{n} raised before and still open (not commented again line by line)"),
    ("review.outside_diff", "（`{loc}`，不在 diff 内）", " (`{loc}`, outside the diff)"),
    (
        "review.footer",
        "<sub>由 Nod 用 {engine} 自动审查。</sub>",
        "<sub>Automated review by Nod using {engine}.</sub>",
    ),
    (
        "review.direct",
        "**结论：Approve。** 由本人直接通过（未等待自动审查完成）。",
        "**Verdict: Approve.** Approved directly by the reviewer (without waiting for the automated review).",
    ),
    (
        "review.dismiss_msg",
        "Nod：新提交审查未通过，撤销之前的 approve",
        "nod: a newer commit did not pass review; withdrawing the earlier approval",
    ),
    ("review.no_body", "（无）", "(none)"),
    // notes
    ("note.withdrawn", "已撤销之前的 {n} 个 approve。", "Withdrew {n} earlier approval(s)."),
    (
        "note.withdraw_failed",
        "⚠️ 之前的 approve 没能撤销，仍然有效。请到 PR 上看看是否需要处理（有的平台只允许管理员撤销）。",
        "⚠️ Could not withdraw the earlier approval; it is still in effect. Check the PR (some hosts only let administrators withdraw approvals).",
    ),
    (
        "note.withdraw_error",
        "⚠️ 检查或撤销之前的 approve 时出错，之前的 approve 可能仍然有效，请到 PR 上确认。",
        "⚠️ Error while checking earlier approvals; an earlier approval may still be in effect.",
    ),
    (
        "note.stale_approve",
        "⚠️ 自动审查之前 approve 过这个 PR 的旧提交，那个 approve 仍然有效，请人工确认新提交。",
        "⚠️ Nod approved an earlier commit of this PR and that approval is still in effect. Check the new commits yourself.",
    ),
    ("note.review_failed", "自动审查失败 {n} 次，没有 approve。原因：{err}", "Automated review failed {n} time(s); not approved. Error: {err}"),
    (
        "note.post_failed",
        "审查有结论，但发到 GitHub 失败 {n} 次，没有 approve。原因：{err}",
        "Review finished but posting to GitHub failed {n} time(s); not approved. Error: {err}",
    ),
    (
        "note.secret_blocked",
        "审查内容疑似包含凭据（{kinds}），已拦截，没有发到 GitHub，也没有 approve。",
        "The review text looked like it contained credentials ({kinds}); it was not posted and the PR was not approved.",
    ),
    ("note.quota_wait", "{engine} 额度用完或被限流，{at} 左右自动重试；恢复前不会 approve。", "{engine} is out of quota or rate limited; Nod tries again around {at} and does not approve until then."),
    ("note.signin_wait", "{engine} 现在用不了（登录过期、没登录或没装好），这个 PR 还没审，也不会 approve。修法：{fix}。修好后会自动重审，不用再点什么。", "{engine} cannot run right now (signed out, sign-in expired or not installed), so this PR is not reviewed or approved yet. To fix: {fix}. Nod reviews it again by itself once that is done."),
    ("note.offline", "已经 {min} 分钟连不上代码平台，这段时间没有审查新的 PR。通常是网络或代理的问题，恢复后会自动继续。最后一次的错误：{err}", "The code host has been unreachable for {min} minutes, so no new PR was reviewed. This is usually the network or a proxy; reviewing resumes by itself. Last error: {err}"),
    ("note.rate_limited", "GitHub 已经限流 {min} 分钟：这个账号短时间内请求太多（同一账号下的其他工具也算在内），这段时间没有发现新的 PR。Nod 按 GitHub 的要求暂停，解除后自动继续。最后一次的错误：{err}", "GitHub has been rate limiting this account for {min} minutes (too many requests in a short time, other tools signed in as you included), so no new PR was found. Nod pauses as GitHub asks and carries on once it lifts. Last error: {err}"),
    ("note.system_failed", "自动审查整轮失败，没有审查任何 PR。原因：{err}", "A whole polling round failed; no PR was reviewed. Error: {err}"),
    // direct approve feedback
    ("direct.interrupted", "操作中断，请在代码托管平台核对批准状态。", "Action interrupted. Check approval status on the code host."),
    ("direct.unavailable", "草稿或试审模式下无法批准。", "Approval is unavailable for drafts or dry runs."),
    ("direct.working", "⏳ 正在直接通过…", "⏳ Approving…"),
    ("direct.closed", "⚠️ PR 已关闭或合并，没有 approve。", "⚠️ The PR is closed or merged; not approved."),
    ("direct.own_pr", "⚠️ 这是你自己的 PR，GitHub 不允许 approve。", "⚠️ This is your own PR; GitHub does not allow approving it."),
    (
        "direct.moved",
        "⚠️ 你点按钮时 PR 已有新提交 {sha}，没有 approve。卡片已刷新，请确认后再点。",
        "⚠️ The PR got a new commit {sha} before you clicked; not approved. The card has been refreshed — check it and click again.",
    ),
    ("direct.failed", "⚠️ 直接通过失败：{err}", "⚠️ Direct approval failed: {err}"),
    ("direct.not_you", "只有本人可以操作", "Only the configured user can do this"),
    ("direct.unknown_pr", "找不到这个 PR 的记录", "No record of this PR"),
    // card
    ("status.merged", "已合并", "Merged"),
    ("status.closed", "已关闭", "Closed"),
    ("status.direct", "已直接通过", "Approved by you"),
    ("status.withdrawn", "已撤回 approve", "Approval withdrawn"),
    ("review.withdrawn_msg", "由本人撤回 approve。", "Approval withdrawn by the reviewer."),
    ("withdraw.failed", "撤回 approve 失败：{err}", "Could not withdraw the approval: {err}"),
    ("status.queued", "排队中", "Queued"),
    ("status.reviewing", "审查中", "Reviewing"),
    ("status.awaiting_ci", "等 CI", "Waiting for CI"),
    ("status.approved", "已 approve", "Approved"),
    ("status.ready", "可以通过", "Looks good"),
    ("status.issues", "有问题", "Has issues"),
    ("status.incomplete", "审查未完成", "Review incomplete"),
    ("status.waiting", "等待引擎额度", "Waiting for engine quota"),
    ("status.manual", "需人工处理", "Needs attention"),
    ("status.out_of_scope", "不在审查范围", "Out of scope"),
    ("card.pr", "PR", "PR"),
    ("card.decision", "平台评审状态", "Host review status"),
    ("card.ci", "CI", "CI"),
    ("card.size", "改动", "Size"),
    ("card.open", "打开", "Open"),
    ("card.draft", "草稿", "Draft"),
    ("card.files", "{n} 文件", "{n} files"),
    ("card.commit", "提交 {sha}", "commit {sha}"),
    ("decision.APPROVED", "已批准", "Approved"),
    ("decision.CHANGES_REQUESTED", "要求修改", "Changes requested"),
    ("decision.REVIEW_REQUIRED", "待审查", "Review required"),
    ("ci.success", "通过", "Passing"),
    ("ci.failure", "失败", "Failing"),
    ("ci.pending", "运行中", "Running"),
    ("ci.none", "无", "None"),
    (
        "card.moved",
        "PR 有新提交 {new}，下面的结论针对 {old}，稍后自动重审。",
        "New commit {new} pushed; the verdict below is for {old}. It will be re-reviewed shortly.",
    ),
    (
        "card.queued",
        "**排队中，前面还有别的 PR**（{since} 开始），这张卡片会自动更新。",
        "**Queued behind another PR** (since {since}). This card updates automatically.",
    ),
    (
        "card.reviewing",
        "**正在审查**（{since} 开始），通常 1 分钟左右出结果，这张卡片会自动更新。",
        "**Reviewing** (since {since}). Usually about a minute; this card updates automatically.",
    ),
    ("card.direct", "**你在 {at} 直接通过了 {sha}**，已以你的身份 approve。", "**You approved {sha} at {at}.**"),
    ("card.aborted", " 进行中的自动审查已中止。", " The running automated review was stopped."),
    (
        "card.awaiting_ci",
        "**结论：没有阻塞问题。** {summary}\n等 CI 跑完后自动 approve。",
        "**Verdict: no blocking issues.** {summary}\nWill approve once CI finishes.",
    ),
    (
        "card.awaiting_ci_none",
        "**结论：没有阻塞问题。** {summary}\n还没看到 CI，{at} 前仍没有就直接 approve。",
        "**Verdict: no blocking issues.** {summary}\nNo CI yet; approves at {at} if none shows up.",
    ),
    ("card.comments_posted", "评论已发到 GitHub。", "Comments are on GitHub."),
    ("card.verdict", "**结论：** {summary}", "**Verdict:** {summary}"),
    ("card.not_approved", "Nod 未自动批准　", "Nod did not auto-approve · "),
    ("card.n_issues", "**{n} 个问题**", "**{n} finding(s)**"),
    ("card.more", "另有 {n} 条，见 GitHub 评审。", "{n} more on GitHub."),
    ("card.btn_direct", "直接通过", "Approve now"),
    ("card.btn_github", "在 GitHub 查看", "Open on GitHub"),
    ("card.btn_review", "评审意见", "View review"),
    ("card.confirm_title", "直接通过这个 PR？", "Approve this PR now?"),
    (
        "card.confirm_text",
        "以你的身份 approve {sha}，并中止正在进行的自动审查。",
        "Approve {sha} as you and stop the running automated review.",
    ),
    ("card.footer", "自动审查 · 更新于 {at}", "Nod · updated {at}"),
    ("card.alert_title", "⚠️ 自动审查整轮失败", "⚠️ Nod round failed"),
    ("card.test_title", "Nod 连通测试", "Nod connectivity test"),
    ("probe.engine", "未找到支持测试的引擎。", "This engine is unavailable for testing."),
    ("probe.exe", "找不到程序，请检查路径", "Check the path to the executable"),
    ("probe.cli", "命令行引擎调用失败，请检查登录状态。", "The CLI failed. Check your sign-in."),
    ("probe.timeout", "模型调用超时。", "The model call timed out."),
    ("probe.empty", "模型没有返回文本。", "The model returned no text."),
    ("probe.length", "模型在回复前已达到输出上限。", "The model hit its output limit before replying."),
    ("probe.missing", "请填写接口地址和模型 ID。", "Enter the base URL and model ID."),
    ("probe.protocol", "请选择支持的 API 协议。", "Select a supported API protocol."),
    ("probe.key", "请检查 API 密钥。", "Check the API key."),
    ("probe.key_missing", "本次请求未携带 API 密钥。请填写密钥后重试。", "This request had no API key. Enter a key and try again."),
    ("probe.access", "请检查密钥是否有权使用此模型。", "Check that the key has access to this model."),
    ("probe.not_found", "请检查接口地址和模型 ID。", "Check the base URL and model ID."),
    ("probe.params", "请检查模型 ID、协议和请求参数。", "Check the model ID, protocol and request parameters."),
    ("api.native_gemini", "中转要求 Gemini 原生协议。请使用 Google GenAI 和中转的 /v1beta 地址。可在引擎设置中切换并测试。", "The relay requires native Gemini requests. Use Google GenAI and the relay’s /v1beta address. Switch and test in engine settings."),
    ("api.gemini_relay_rejected", "已使用 Google GenAI 和 /v1beta。请核对中转地址前缀，并确认密钥可访问 Gemini 原生接口。", "This request already uses Google GenAI at /v1beta. Check the relay path prefix and the key’s access to native Gemini."),
    ("api.gemini_route", "当前 Google GenAI 的 /v1 路径不支持此请求。如果中转要求 Gemini 原生接口，请切换到 /v1beta。", "This Google GenAI /v1 route does not support the request. Switch to /v1beta if the relay requires native Gemini requests."),
    ("api.openai_responses", "当前模型在 Chat Completions 协议下无法同时使用工具调用与默认 reasoning_effort，请在引擎设置中切换为 OpenAI Responses 协议并测试。", "This model rejects function tools with the default reasoning_effort in Chat Completions. Switch to the OpenAI Responses protocol in engine settings and test."),
    ("probe.limit", "请检查额度或稍后重试。", "Check your quota or try again later."),
    ("probe.rejected", "模型服务返回错误。", "The model service returned an error."),
    ("probe.invalid", "无法读取 JSON 回复，请检查接口地址和协议。", "Could not read a JSON reply. Check the base URL and protocol."),
    ("probe.network", "调用失败，请检查网络、接口地址和协议。", "Check the connection, base URL and protocol."),
    ("sys.approved", "已 approve", "Approved"),
    // the comments always go up: what a notification has to say is whether it was approved
    ("sys.commented", "未 approve", "Not approved"),
    ("sys.waiting", "审查引擎暂时用不了，恢复后自动重试", "The review engine cannot run right now; Nod retries by itself"),
    ("sys.failed", "审查失败", "Review failed"),
    ("sys.direct", "已直接通过", "Approved directly"),
    ("robot.test_body", "能看到这条消息，说明机器人配置正确。", "If you can read this, the robot is configured correctly."),
    ("sys.test_body", "能看到这条通知，说明系统通知可用。", "If you can see this, desktop notifications work."),
    ("card.test_body", "收到这条消息说明飞书机器人配置正确。", "If you can read this, the Feishu bot is configured correctly."),
];

/// Reasons that say nothing about code quality: the code looks fine, the rules just do not allow auto-approval.
pub const NON_QUALITY_REASONS: [&str; 10] = [
    "engine_no_approve",
    "closed_while_waiting",
    "closed_before_posting",
    "ci_pending",
    "ci_none_wait",
    "ci_timeout",
    "own_pr",
    "approve_disabled",
    "approve_repo",
    "approve_author",
];

pub fn t(lang: &str, key: &str) -> String {
    TABLE
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, zh, en)| if lang == "en" { *en } else { *zh })
        .unwrap_or(key)
        .to_string()
}

/// Translate and fill `{name}` placeholders.
pub fn tf(lang: &str, key: &str, args: &[(&str, &str)]) -> String {
    let mut s = t(lang, key);
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

pub fn reason_text(lang: &str, reason: &str) -> String {
    match reason.split_once(':') {
        Some(("unable", detail)) => tf(lang, "reason.unable", &[("detail", detail)]),
        _ => t(lang, &format!("reason.{reason}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_unique_and_placeholders_match() {
        let mut seen = std::collections::HashSet::new();
        for (k, zh, en) in TABLE {
            assert!(seen.insert(*k), "duplicate {k}");
            let ph = |s: &str| {
                let mut v: Vec<String> = s
                    .split('{')
                    .skip(1)
                    .filter_map(|p| p.split_once('}').map(|x| x.0.to_string()))
                    .collect();
                v.sort();
                v
            };
            assert_eq!(ph(zh), ph(en), "{k}");
        }
    }

    #[test]
    fn reasons() {
        assert_eq!(reason_text("en", "ci_failed"), "CI failed");
        assert_eq!(
            reason_text("en", "unable:too big"),
            "review could not finish: too big"
        );
        assert_eq!(
            reason_text("zh-CN", "own_pr"),
            "这是你自己的 PR，GitHub 不允许 approve"
        );
    }
}
