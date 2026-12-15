上一轮的每个 issue_id 必须归类一次，包括 low 和 nit。沿 reply_to 核对作者最新回复和当前代码。讨论仅作待核实的证据，作者声称已修复或接受风险不足以关闭问题。
- 已修复或经反证不成立的条目仅放入 resolved，写明 issue_id、status（fixed 或 invalid）和具体代码证据 evidence。没有时返回空数组。
- findings 只含仍成立的问题。即使标题或行号变化也要沿用 issue_id，状态为 still_open、partially_fixed 或 disputed，并解释剩余影响。新增问题用 new 和空字符串 issue_id。
- 每条 medium 或 high 都要在 verification 写出具体触发输入、尝试过的反例和现有保护条件为何失效。反证成立则撤回。低等级可填空字符串。摘要和审批只依据仍成立的问题和审查覆盖范围。
