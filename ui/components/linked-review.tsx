import { useEffect, useState } from "preact/hooks";
import { api, type Row } from "../api";
import type { LinkedPreview, LinkedReview } from "../bindings";
import { t, has } from "../i18n";
import { useStore } from "../store";
import { Button, Dialog, LinkButton, Note, Select, TextArea, TextInput, cx, errText } from "../ui";

function label(name: string) {
  const key = "link." + name;
  return has(key) ? t(key) : name;
}
function memberStatus(name: string) {
  if (name === "posted") return t("st.posted.COMMENT");
  const key = "st." + name;
  return has(key) ? t(key) : name;
}

function Receipt({ ticket, accepted, rejected }: { ticket: string; accepted: () => void; rejected: () => void }) {
  useEffect(() => {
    let live = true;
    let timer = 0;
    const poll = async () => {
      let state;
      try { state = await api.linkedReceipt(ticket); }
      catch { state = null; }
      if (!live) return;
      if (state === "accepted") accepted();
      else if (state) rejected();
      else timer = window.setTimeout(poll, 1000);
    };
    void poll();
    return () => { live = false; clearTimeout(timer); };
  }, [ticket]);
  return <Note>{t("link.wait")}</Note>;
}

type DialogProps = {
  initial?: string; group?: LinkedReview; onBack?: () => void; onClose: (started?: string) => void;
};

export function LinkedDialog({ initial, group, onBack, onClose }: DialogProps) {
  const { loaded, refresh } = useStore();
  const forges = loaded.config.forges;
  const accounts = forges?.length ? forges.filter(a => a.enabled).map(a => a.id) : ["github"];
  const [account, setAccount] = useState(group?.plan.account ?? accounts[0] ?? "");
  const [raw, setRaw] = useState(group?.plan.members.map(m => m.key).join("\n") ?? initial ?? "");
  const [fields, setFields] = useState(group?.plan.fields.join(", ") ?? "");
  const [result, setResult] = useState<LinkedPreview | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const input = raw.split(/\s+/).filter(Boolean);
  const names = fields.split(/[,，\s]+/).filter(Boolean);
  const run = async () => {
    setBusy(true); setError("");
    try {
      setResult(await api.linkedReview(account, input, names, ready ? result.version : ""));
    } catch (e) { setError(errText(e)); setResult(null); }
    finally { setBusy(false); }
  };
  const reset = () => { setResult(null); setError(""); };
  const ready = !!result?.version && !result.issues.length;
  const waiting = result?.ticket;
  return <Dialog title={t("link.title")} onClose={() => onClose()} footer={!waiting && <>
    {onBack && <Button disabled={busy} kind="quiet" onClick={onBack}>{t("link.single")}</Button>}
    <Button disabled={!account || !names.length || !input.length} kind="primary" busy={busy} onClick={run}>
      {t(ready ? "link.start" : "link.preview")}
    </Button>
  </>}>
    <Note>{t("link.about")}</Note>
    <fieldset class="grid gap-[10px] min-w-0 wrap-anywhere p-0 m-0 border-0" disabled={busy || !!waiting}>
      <span class="text-[12px] text-text-2">{t("link.account")}</span>
      {group || accounts.length < 2 ? <strong>{account || "—"}</strong> :
        <Select value={account} options={accounts.map(a => [a,a])} onChange={v => { reset(); setAccount(v); }} />}
      <label class="grid gap-[5px] min-w-0 wrap-anywhere">{t("link.links")}
        <TextArea rows={3} mono value={raw} readOnly={!!group} aria-label={t("link.links")}
          placeholder={"org/api#41\norg/sdk#89"} class="min-h-[66px]" onInput={v => { reset(); setRaw(v); }} />
      </label>
      <label class="grid gap-[5px] min-w-0 wrap-anywhere">{t("link.fields")}
        <TextInput value={fields} placeholder="amount, status" aria-label={t("link.fields")}
          onInput={v => { reset(); setFields(v); }} />
      </label>
    </fieldset>
    <p class="text-[12px] text-text-2">{t("link.limits")}</p>
    {result && <div class="grid gap-[10px] min-w-0 wrap-anywhere px-3 py-[10px] bg-surface-2 rounded-sm">
      {result.plan.members.map((m,i) => <div class="flex items-baseline gap-x-[10px] gap-y-[5px] flex-wrap" key={m.key}>
        {!result.issues.length && <span class="text-[12px] text-text-2">{t(i ? "link.in" : "link.out")}</span>}
        <bdi class="font-mono text-[12px]">{m.key}</bdi>
        <span class="text-[12px] font-mono ms-auto" title={m.head}>{m.head.slice(0,8)} → {m.base}</span>
      </div>)}
    </div>}
    {!!result?.plan.criteria?.length && <p class="text-[12px]">{t("link.criteria")} · {result.plan.criteria.join(", ")}</p>}
    {result?.issues.map(msg => <Note tone="warn">{msg}</Note>)}
    {ready && !waiting && <Note tone="warn">{t("link.cost")}</Note>}
    {error && <Note tone="bad">{error}</Note>}
    {waiting && <Receipt ticket={waiting}
      accepted={() => { void refresh(); onClose(account + "/" + result.plan.members[0].key); }}
      rejected={() => { setResult(null); setError(t("link.changed")); }} />}
  </Dialog>;
}

export function LinkedPanel({ row }: { row: Row }) {
  const { refresh, go } = useStore();
  const group = row.linked!;
  const [rebuild, setRebuild] = useState(false);
  const [release, setRelease] = useState(false);
  const [ticket, setTicket] = useState("");
  const [error, setError] = useState("");
  const retryable = !["reviewing","ready"].includes(group.state);
  const remove = async () => {
    setError("");
    try { setTicket(await api.releaseLinked(row.account, row.key, group.id)); }
    catch (e) { setError(errText(e)); }
    setRelease(false);
  };
  return <section class="grid gap-[10px] min-w-0 wrap-anywhere my-3 p-[14px] border border-border rounded-sm">
    <div class="flex items-baseline gap-x-[10px] gap-y-[5px] flex-wrap">
      <strong>{t("link.comment_only")}</strong>
      <span class={cx("text-[12px]", retryable && group.state !== "posted" ? "text-warn" : "text-text-2")}>{label(group.state)}</span>
    </div>
    {!!group.plan.criteria?.length && <div class="text-[12px]">{t("link.criteria")} · {group.plan.criteria.join(", ")}</div>}
    <div class="grid gap-[10px] min-w-0 wrap-anywhere px-3 py-[10px] bg-surface-2 rounded-sm">
      {group.plan.members.map((member, i) => {
        const peer = row.linked_members.find(([key]) => key === member.key);
        const facts = peer?.[2] ?? [];
        return <div key={member.key}>
          <div class="flex items-baseline gap-x-[10px] gap-y-[5px] flex-wrap">
            <span class="text-[12px] text-text-2">{t(i ? "link.in" : "link.out")}</span>
            <LinkButton mono class="text-start wrap-anywhere" onClick={() => go("reviews", row.account + "/" + member.key)}>{member.key}</LinkButton>
            <span class="text-[12px] text-text-2 ms-auto" title={member.head}>{member.head.slice(0,8)} · {memberStatus(peer?.[1] ?? "stale")}</span>
          </div>
          {group.plan.fields.map(field => {
            const f = facts.find(v => v.field === field);
            const edge = group.edges.find(e => e.consumer === member.key && e.field === field);
            return <div class="text-[12px] flex items-baseline gap-x-[10px] gap-y-[5px] flex-wrap mt-1" key={field}>
              <span class="font-mono text-[12px]">{field} · {f && f.previous?.length && f.changed ? f.previous.join(" | ") + " → " : ""}{f ? f.types.join(" | ") : "—"}</span>
              {f && <bdi class="text-text-2 font-mono text-[12px]">{f.path}:{f.line}</bdi>}
              {edge && <strong class={cx("ms-auto", edge.result === "incompatible" || edge.order === "bridge" ? "text-bad" : "text-text-2")}>
                {label(edge.result)}{edge.order && " · " + label(edge.order)}
              </strong>}
            </div>;
          })}
        </div>;
      })}
    </div>
    <div class="text-[12px] text-text-2">{t("link.local")}</div>
    <div class="flex items-baseline gap-x-[10px] gap-y-[5px] flex-wrap">
      {retryable && <Button small icon="refresh" disabled={!!ticket} onClick={() => setRebuild(true)}>{t("link.rebuild")}</Button>}
      <Button small kind="quiet" disabled={!!ticket} onClick={() => setRelease(true)}>{t("link.release")}</Button>
    </div>
    {error && <Note tone="bad">{error}</Note>}
    {ticket && <Receipt ticket={ticket} accepted={() => { setTicket(""); void refresh(); }}
      rejected={() => { setTicket(""); setError(t("link.changed")); }} />}
    {rebuild && <LinkedDialog group={group} onClose={() => setRebuild(false)} />}
    {release && <Dialog title={t("link.release")} onClose={() => setRelease(false)} footer={<>
      <Button onClick={() => setRelease(false)}>{t("btn.cancel")}</Button>
      <Button kind="primary" onClick={remove}>{t("link.release")}</Button>
    </>}><p>{t("link.release_help")}</p></Dialog>}
  </section>;
}
