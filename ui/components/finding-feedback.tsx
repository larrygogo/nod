import { useEffect, useState } from "preact/hooks";
import { api } from "../api";
import type { FeedbackView, Lesson } from "../bindings";
import { t, type Key } from "../i18n";
import { useStore } from "../store";
import { Button, Dialog, Note, Select, TextArea, errText } from "../ui";

const labels: Record<string, Key> = { real: "fb.real", false_positive: "fb.false", fixed: "fb.fixed", allowed: "fb.allowed", unsure: "fb.unsure" };
const expiry = (seconds: number) => t("fb.expires", { date: new Date(seconds * 1000).toLocaleDateString() });

export function FindingFeedback({ value, title }: { value: FeedbackView; title: string }) {
  const { refresh, toast } = useStore();
  const [v, setView] = useState(value);
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState("real");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => { setView(value); }, [
    value.event, value.similar_prs, value.regression, value.eligible,
    value.label, value.evidence, value.guidance, value.expires,
  ]);
  const change = async (action: string) => {
    setBusy(true);
    try {
      const { account, key, head, run, issue, event: prev } = v;
      const next = await api.feedback({ account, key, head, run, issue, prev, action,
        note: action === "undo" ? "" : note.trim(), event: crypto.randomUUID() });
      setView(next);
      setOpen(false);
      toast(t("fb.saved"));
      await refresh();
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const canApprove = v.eligible && !!v.evidence && !v.guidance && ["false_positive", "allowed"].includes(v.label);
  const caption = labels[v.label] ? t(labels[v.label]) : t("fb.title");
  return <div class="mt-[5px]">
    {v.regression && <span class="text-[12px]">{t("fb.regression")} · </span>}
    <Button small kind="quiet" onClick={() => { setError(""); setNote(""); setOpen(true); }}>{caption}</Button>
    {open && <Dialog title={t("fb.title")} onClose={() => { if (!busy) setOpen(false); }} footer={<>
      {v.label && <Button disabled={busy} onClick={() => change("undo")}>{t("fb.undo")}</Button>}
      {canApprove && <Button kind="primary" busy={busy} disabled={!note.trim() || note.trim() === v.evidence}
        onClick={() => change("approve")}>{t("fb.approve")}</Button>}
      {!v.label && <Button kind="primary" busy={busy} onClick={() => change(label)}>{t("btn.save")}</Button>}
    </>}>
      <div class="grid gap-[10px] wrap-anywhere">
        <strong>{title}</strong>
        <Note>{t("fb.local")}</Note>
        {v.similar_prs >= 2 && <Note>{t("fb.candidate", { n:v.similar_prs })}</Note>}
        {!v.label ? <Select value={label} options={Object.entries(labels).map(([k, name]) => [k, t(name)])}
          onChange={setLabel} /> : <p>{caption} · {v.evidence || t("fb.no_evidence")}</p>}
        {v.guidance && <Note>{v.guidance} · {expiry(v.expires)}</Note>}
        {canApprove && <Note tone="warn">{t("fb.consent")}</Note>}
        {(!v.label || canApprove) && <TextArea rows={4} maxLength={500} value={note}
          aria-label={t(canApprove ? "fb.guidance" : "fb.evidence")} placeholder={t(canApprove ? "fb.guidance" : "fb.evidence")}
          onInput={setNote} />}
        {error && <Note tone="bad">{error}</Note>}
      </div>
    </Dialog>}
  </div>;
}

export function LessonList({ account, repo }: { account: string; repo: string }) {
  const { toast, refresh } = useStore();
  const [items, setItems] = useState<Lesson[] | null>(null);
  const [error, setError] = useState("");
  const load = async () => {
    setError("");
    try { setItems(await api.lessons(account, repo)); }
    catch (e) { setError(errText(e)); }
  };
  const revoke = async (item: Lesson) => {
    try {
      await api.revokeLesson(account, repo, item.event);
      toast(t("fb.revoked"));
      await load();
      await refresh();
    } catch (e) { setError(errText(e)); }
  };
  return <>
    <Button small onClick={load} disabled={!repo}>{t("fb.manage")}</Button>
    {items?.length === 0 && <p class="text-text-2 text-[12px]">{t("fb.none")}</p>}
    {items?.map((item) => <div key={item.event} class="grid gap-[5px] justify-items-start py-[10px] wrap-anywhere">
      <span class="text-text-2 text-[12px]">{item.key} · {item.event.slice(0, 8)} · {expiry(item.expires)}</span>
      <p class="whitespace-pre-wrap">{item.guidance}</p>
      <Button small onClick={() => revoke(item)}>{t("fb.revoke")}</Button>
    </div>)}
    {error && <Note tone="bad">{error}</Note>}
  </>;
}
