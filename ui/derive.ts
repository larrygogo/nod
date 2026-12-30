// What the pages read out of the review rows: whether Nod approved, whether a PR waits on you, and the numbers behind
// the overview's sentence and charts. Pure functions of Row, so every page counts the same way.
import type { Finding, Row } from "./api";

export const SEV = ["high", "medium", "low", "nit"] as const;
export type Sev = (typeof SEV)[number];

export const isOpen = (r: Row) => r.pr_state !== "merged" && r.pr_state !== "closed";
export const isActive = (r: Row) => ["queued", "reviewing", "awaiting_ci", "retry"].includes(r.status);

/** Nod's approval stands for this PR: approved by the rules, by you, or an earlier approval that was not withdrawn. */
export const isApproved = (r: Row) => r.event === "APPROVE" || r.status === "direct_approved"
  || ((r.status === "closed" || r.status === "posted") && r.earlier_approved);

/** The review went up (comments always do) but Nod did not approve. Comments and approval are not exclusive: this is
 *  "commented and not approved", the only case where the comment is the whole outcome. */
export const isNotApproved = (r: Row) => !isApproved(r)
  && (r.event === "COMMENT" || (r.status === "closed" && r.commented) || r.status === "withdrawn");

/** An open PR that waits on you: the review failed, or Nod commented and did not approve, so approving is your call. */
export const needsYou = (r: Row) => isOpen(r) && (r.status === "failed" || (r.status === "posted" && r.event === "COMMENT"));

export function sevCounts(findings: Finding[]): Record<Sev, number> {
  const c = { high: 0, medium: 0, low: 0, nit: 0 };
  for (const f of findings) if (f.severity in c) c[f.severity as Sev]++;
  return c;
}

const DAY = 86400;
/** Local midnight of the day `back` days before `ts` (by the calendar, so a daylight-saving change does not shift it). */
export function dayStart(ts: number, back = 0): number {
  const d = new Date(ts * 1000);
  d.setHours(0, 0, 0, 0);
  if (back) d.setDate(d.getDate() - back);
  return d.getTime() / 1000;
}

/** Every review round in the rows, with the PR it belongs to. */
export function allRounds(rows: Row[]) {
  return rows.flatMap((r) => r.rounds.map((x) => ({ ...x, row: r })));
}

/** The last `days` days, oldest first: how many reviews went up each day, split by whether Nod approved. A withdrawn
 *  approval does not count as one; a round still waiting for CI (comments up, no outcome yet) counts as neither. */
export function daily(rows: Row[], days: number, now = Date.now() / 1000) {
  const out = Array.from({ length: days }, (_, i) => ({ day: dayStart(now, days - 1 - i), approved: 0, commented: 0, timed: 0, seconds: 0 }));
  for (const x of allRounds(rows)) {
    const i = Math.round((dayStart(x.at) - out[0].day) / DAY);
    if (i < 0 || i >= days) continue;
    if (!x.error && x.duration_s != null) {
      out[i].timed++;
      out[i].seconds += x.duration_s;
    }
    if (x.event === "APPROVE" && !x.direct && !x.withdrawn) out[i].approved++;
    else if (x.event === "COMMENT") out[i].commented++;
  }
  return out;
}

export interface EngineMetric {
  engine: string;
  /** Counted per model (`byModel`): the model ("" = the engine's default); otherwise undefined. */
  model?: string;
  rounds: number;
  prs: number;
  approved: number;
  commented: number;
  failed: number;
  sev: Record<Sev, number>;
  ownFindings: number;
  oldFindings: number;
  followUps: number;
  fixed: number;
  /** Settled PRs whose last posted review was this engine's and held back. */
  heldSettled: number;
  /** Of those, the ones you approved anyway with "Approve now". */
  overridden: number;
  /** Input tokens of the rounds whose endpoint said how many came from its prompt cache, and that many. */
  input: number;
  cached: number;
  /** Tokens of the rounds whose engine said what it used: their input, their output (where said), and how many such
   *  rounds there were. */
  tokIn: number;
  tokOut: number;
  metered: number;
  complete: number;
  completeTokens: number;
}

/** From when on the comparison counts: one time for everything, or one per engine and model. */
export type Since = number | ((engine: string, model: string) => number);

/** The rows with only the rounds the comparison counts (`since`); a row left with none drops out, unless it failed
 *  before failed rounds were recorded and its failure is recent enough. */
type CountedRow = Row & { legacyFailure: boolean };

function countedRows(all: Row[], since: Since): CountedRow[] {
  const from = typeof since === "number" ? () => since : since;
  const included = (at: number, cutoff: number) => !cutoff || at > cutoff;
  return all.map((r) => ({
    ...r,
    legacyFailure: r.status === "failed" && !r.disputed && !r.manual_review && included(r.at, from(r.engine, "")) && !r.rounds.some((x) => x.error && x.engine),
    rounds: r.rounds.filter((x) => included(x.at, from(x.engine || r.engine, x.model))),
  })).filter((r) => r.rounds.length > 0 || r.legacyFailure);
}

/** A row's failures: one per failed round (per engine that ran); a record from before failed rounds were kept has
 *  only its failed status, counted once for its engine's default model. */
function failuresOf(r: CountedRow): { engine: string; model: string; error: string; at: number; tries: number }[] {
  const rounds = r.rounds.filter((x) => x.error && x.engine);
  if (rounds.length > 0) return rounds.map((x) => ({ engine: x.engine, model: x.model ?? "", error: x.error ?? "", at: x.at, tries: x.tries || 1 }));
  return r.legacyFailure && r.engine ? [{ engine: r.engine, model: "", error: r.error ?? "", at: r.at, tries: 1 }] : [];
}

/** What kind of trouble a failure was, in words a user acts on. A short, fixed list: the messages themselves vary
 *  without end (ids, ports, wording), the kinds do not. */
export const CAUSES = ["quota", "signin", "missing", "server", "network", "timeout", "format", "engine", "other"] as const;
export type Cause = (typeof CAUSES)[number];

/** The kind of a failure message. First match wins: a Kimi Code exit that carries the provider's HTTP 503 is the
 *  provider's trouble, not the engine's, and so is a 503 whose text mentions an API key. */
export function failureCause(text: string): Cause {
  const s = text.toLowerCase();
  if (/usage limit|hit your .*limit|rate.?limit|quota|insufficient_quota|too many requests|http 429|额度/.test(s)) return "quota";
  // a provider's 5xx is its trouble even when its text mentions a key
  if (/http 5\d\d|error: 5\d\d|no available account|all accounts busy|overloaded|server_error|bad gateway|service unavailable|upstream/.test(s)) return "server";
  if (/authenticat|oauth|unauthori[sz]ed|http 40[13]\b|not logged in|log ?in again|invalid api key|api key/.test(s)) return "signin";
  if (/not found on path|no model configured/.test(s)) return "missing";
  if (/cannot reach|connection failed|connect error|connection reset|dns|tls|certificate|os error 100(48|51|53|54|60|61|65)/.test(s)) return "network";
  if (/did not finish within|timed out|timeout/.test(s)) return "timeout";
  if (/verdict|json|no message content|cut off|output limit|structured|malformed|refusal|filtered/.test(s)) return "format";
  if (/exited|returned an error|error_during_execution|error_max_turns/.test(s)) return "engine";
  return "other";
}

/** One kind of trouble an engine had, and every time it did. */
export interface FailureGroup {
  cause: Cause;
  count: number;
  last: number;
  /** The message of the latest failure of this kind, as the engine gave it. */
  latest: string;
  /** Each distinct message under it (see failureKind), the most frequent first, as the engine last worded it. */
  texts: { text: string; count: number }[];
  /** The PRs it happened on, latest first, each once. */
  prs: { account: string; key: string; title: string }[];
}

/** What a failure message says once what changes from one time to the next is taken out: ids (request ids, hashes),
 *  addresses, ports, columns, clock times and waits. A number that names the kind of failure stays: an HTTP status,
 *  an exit code, an OS error. */
export function failureKind(text: string): string {
  const s = text.trim().replace(/\s+/g, " ").toLowerCase()
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>")
    // a random id mixes letters and digits ("req_011cva8q…", "chatcmpl-9x7…", a commit hash, a temp folder's "xk3p9q");
    // a model name's parts are short or switch between letters and digits once ("opus45")
    .replace(/[a-z0-9]{6,}/g, (m) => {
      if (!/\d/.test(m) || !/[a-z]/.test(m) || /^0x[0-9a-f]+$/.test(m)) return m;
      const switches = (m.match(/[a-z](?=\d)|\d(?=[a-z])/g) ?? []).length;
      return m.length >= 10 || (m.length >= 7 && /^[0-9a-f]+$/.test(m)) || switches >= 3 ? "<id>" : m;
    });
  // a hex code ("exit code: 0xc0000005", an HRESULT) names the failure and stays whole
  return s.replace(/0x[0-9a-f]+|\d+(?:[.:]\d+)*/g, (m, at: number) =>
    // kept only as a whole number: "error: 127.0.0.1:18765" is an address, "error: 529" a status
    m.startsWith("0x") || (/^\d+$/.test(m)
      && (/(?:http |status |status: |code |exited some\(|exitstatus\(|os error )$/.test(s.slice(Math.max(0, at - 14), at))
        || (/^\d{3}$/.test(m) && s.slice(Math.max(0, at - 7), at) === "error: "))) ? m : "<n>")
    .replace(/<n> ?(?:am|pm)(?![a-z])/g, "<time>")
    .replace(/(?:<n> ?(?:days?|d|hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s|天|小时|分钟|秒)(?![a-z]) ?)+/g, "<wait> ");
}

/** Why one engine — or one of its models (`model`: "" = the default) — failed, the same failures the comparison counts
 *  (`since`), the most frequent reason first. */
export function failureReasons(all: Row[], engine: string, model?: string, since: Since = 0): FailureGroup[] {
  type Pr = FailureGroup["prs"][number] & { at: number };
  type Text = { text: string; count: number; last: number };
  const groups = new Map<Cause, { count: number; last: number; latest: string; texts: Map<string, Text>; prs: Map<string, Pr> }>();
  for (const r of countedRows(all, since)) {
    for (const f of failuresOf(r)) {
      if (f.engine !== engine || (model !== undefined && f.model !== model)) continue;
      const text = f.error.trim();
      const cause = failureCause(text);
      let g = groups.get(cause);
      if (!g) groups.set(cause, (g = { count: 0, last: -Infinity, latest: "", texts: new Map(), prs: new Map() }));
      g.count += f.tries;
      if (f.at >= g.last) { g.last = f.at; g.latest = text; }
      const k = failureKind(text);
      const x = g.texts.get(k);
      if (!x) g.texts.set(k, { text, count: f.tries, last: f.at });
      else { x.count += f.tries; if (f.at >= x.last) { x.last = f.at; x.text = text; } }
      const id = `${r.account}/${r.key}`;
      const pr = g.prs.get(id);
      if (!pr) g.prs.set(id, { account: r.account, key: r.key, title: r.title, at: f.at });
      else pr.at = Math.max(pr.at, f.at);
    }
  }
  return [...groups.entries()]
    .map(([cause, g]) => ({ cause, count: g.count, last: g.last, latest: g.latest,
      texts: [...g.texts.values()].sort((a, b) => b.count - a.count || b.last - a.last).map(({ text, count }) => ({ text, count })),
      prs: [...g.prs.values()].sort((a, b) => b.at - a.at).map(({ account, key, title }) => ({ account, key, title })) }))
    .sort((a, b) => b.count - a.count || b.last - a.last);
}

/** Per-engine quality metrics computed from recorded review history:
 *  - approve rate: auto-approved rounds / decided rounds
 *  - fix rate: after this engine flagged high/medium PR issues, how often the next reviewed commit had fewer
 *  - bypass rate: among settled PRs this engine's last posted review held back, how often you approved anyway
 *    ("Approve now"); someone else's approval or merge is theirs, and PRs on an "always approve" rule are left out
 *  - avg findings & severity mix: PR-introduced findings per round, plus pre-existing issue noise
 *  `since` (epoch seconds, 0 = everything; or one per engine and model): only rounds from then on count, so a reset
 *  starts the comparison afresh — for everything, one engine or one model — without deleting any review.
 *  `byModel`: one line per engine and model instead of per engine. */
export function engineMetrics(all: Row[], since: Since = 0, byModel = false): EngineMetric[] {
  const rows = countedRows(all, since);
  const map = new Map<string, EngineMetric & { prSet: Set<string> }>();
  const get = (id: string, model = "") => {
    const k = byModel ? `${id}\u0000${model}` : id;
    let m = map.get(k);
    if (!m) {
      m = {
        engine: id, ...(byModel ? { model } : {}), rounds: 0, prs: 0, approved: 0, commented: 0, failed: 0,
        sev: { high: 0, medium: 0, low: 0, nit: 0 }, ownFindings: 0, oldFindings: 0,
        followUps: 0, fixed: 0, heldSettled: 0, overridden: 0, input: 0, cached: 0, tokIn: 0, tokOut: 0, metered: 0,
        complete: 0, completeTokens: 0, prSet: new Set(),
      };
      map.set(k, m);
    }
    return m;
  };
  const serious = (fs: Finding[]) => fs.filter((f) => f.introduced_by_pr && (f.severity === "high" || f.severity === "medium")).length;

  for (const r of rows) {
    const prKey = `${r.account}/${r.key}`;
    for (const f of failuresOf(r)) {
      const m = get(f.engine, f.model);
      m.failed += f.tries;
      m.prSet.add(prKey);
    }
    // Chronological AI-reviewed rounds (skip bare human direct-approve entries, unposted rounds, and failed rounds).
    const aiRounds = [...r.rounds].reverse().filter((x) => !!x.event && !x.error && (x.has_summary || x.summary || x.findings.length > 0) && (x.engine || r.engine));
    for (let i = 0; i < aiRounds.length; i++) {
      const x = aiRounds[i];
      const eid = x.engine || r.engine;
      if (!eid) continue;
      const m = get(eid, x.model);
      m.rounds++;
      m.prSet.add(prKey);
      if (x.input_tokens && x.cached_tokens != null) {
        m.input += x.input_tokens;
        m.cached += x.cached_tokens;
      }
      if (!x.partial_usage && x.input_tokens != null && x.output_tokens != null) {
        m.complete++;
        m.completeTokens += x.input_tokens + x.output_tokens;
      }
      if (x.input_tokens != null || x.output_tokens != null) {
        m.tokIn += x.input_tokens ?? 0;
        m.tokOut += x.output_tokens ?? 0;
        m.metered++;
      }
      const sNow = serious(x.findings);
      if (x.event === "APPROVE" && !x.direct && !x.withdrawn && sNow === 0) m.approved++;
      else if (x.event === "COMMENT") m.commented++;

      for (const f of x.findings) {
        if (f.introduced_by_pr) {
          m.ownFindings++;
          if (f.severity in m.sev) m.sev[f.severity as Sev]++;
        } else {
          m.oldFindings++;
        }
      }

      // Convergence: engine flagged blocking issues and a subsequent commit was reviewed.
      if (x.event !== "APPROVE" && sNow > 0 && i + 1 < aiRounds.length) {
        m.followUps++;
        if (serious(aiRounds[i + 1].findings) < sNow) m.fixed++;
      }
    }

    // Bypass rate: among settled PRs whose latest posted AI review was by this engine and held back (high/medium PR
    // issues or not recommended), how many you approved anyway ("Approve now"). Only your own call counts: a merge on
    // someone else's approval is not yours, and a PR on an "always approve" rule is approved by the rule.
    // Only a round whose outcome actually went up on the code host counts: a review that finished after the PR was
    // already merged (nothing posted) blocked nobody.
    const lastAi = aiRounds.filter((x) => x.event).pop();
    if (lastAi) {
      const eid = lastAi.engine || r.engine;
      const settled = r.direct || !isOpen(r);
      if (eid && settled && !r.always && !r.linked) {
        // r.ai_blocked describes the current verdict, which is only this round's when no later commit was reviewed.
        const current = lastAi === aiRounds[aiRounds.length - 1] && lastAi.sha === r.sha;
        // An "Approve now" round keeps the AI's own review, so it still says whether the AI held back.
        const aiBlocked = (lastAi.event !== "APPROVE" || lastAi.direct) && (current && r.ai_blocked != null ? r.ai_blocked : serious(lastAi.findings) > 0);
        if (aiBlocked) {
          const m = get(eid, lastAi.model);
          m.heldSettled++;
          if (r.direct) m.overridden++;
        }
      }
    }
  }

  return [...map.values()]
    .map(({ prSet, ...m }) => ({ ...m, prs: prSet.size }))
    .filter((m) => m.rounds > 0 || m.failed > 0)
    .sort((a, b) => b.rounds - a.rounds || b.prs - a.prs);
}

/** The last seven days (today and the six before, not the calendar week) in numbers: PRs reviewed, review rounds, PRs
 *  Nod approved, PRs held back with a high-severity issue. */
export function week(rows: Row[], now = Date.now() / 1000) {
  const from = dayStart(now, 6);
  // a review that failed gave no verdict: not counted as one done
  const rounds = allRounds(rows).filter((x) => x.at >= from && !x.error);
  const prs = new Set(rounds.map((x) => `${x.row.account}/${x.row.key}`));
  const inWeek = rows.filter((r) => prs.has(`${r.account}/${r.key}`));
  return {
    prs: prs.size,
    rounds: rounds.length,
    approved: inWeek.filter(isApproved).length,
    held: inWeek.filter((r) => !isApproved(r) && r.findings.some((f) => f.severity === "high" && f.introduced_by_pr)).length,
  };
}
