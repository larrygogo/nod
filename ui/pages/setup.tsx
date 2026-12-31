// First launch: code host → review engine → notifications → done.
import { useEffect, useRef, useState } from "preact/hooks";
import { activeChannels, api, enabledEngines, getPath, setPath, type Check, type Config, type Plugin } from "../api";
import { useStore } from "../store";
import { Checks } from "../components/checks-list";
import { ChoiceCard } from "../components/choice-card";
import { GithubSignIn } from "../components/github-signin";
import { Icon } from "../icons";
import { lang, setLang, t } from "../i18n";
import { Badge, Button, Disclosure, Field, Note, SecretInput, Select, Switch, TextInput, cx, errText, isAddress } from "../ui";

/** One option. When picked, its settings open right below it. */
function Choice({ p, selected, onPick, multi, children }: {
  p: Plugin; selected: boolean; onPick: () => void; multi?: boolean; children?: preact.ComponentChildren;
}) {
  return (
    <ChoiceCard
      icon={p.icon}
      title={p.name}
      description={p.description}
      selected={selected}
      multi={multi}
      onPick={onPick}
      badges={p.badges.map((b) => (
        <Badge key={b.text} tone={b.tone === "warn" ? "warn" : "cap"} class="font-medium h-[18px] text-[11px]">
          {b.text}
        </Badge>
      ))}
    >
      {children}
    </ChoiceCard>
  );
}

type Get = (k: string) => unknown;
type Set = (k: string, v: unknown) => void;

function PluginFields({ p, get, set, more, openIfSet }: { p: Plugin; get: Get; set: Set; more?: string; openIfSet?: boolean }) {
  const need = p.fields.filter((f) => !f.optional);
  const opt = p.fields.filter((f) => f.optional);
  const [openAtFirst] = useState(() => !!openIfSet && opt.some((f) => { const v = get(f.key); return v !== undefined && v !== "" && v !== false && v !== null; }));
  return (
    <>
      {need.length > 0 && <FieldList fields={need} get={get} set={set} />}
      {opt.length > 0 && (
        <Disclosure
          open={openAtFirst}
          class={need.length > 0 ? "mt-3" : "mt-0"}
          summaryClass="inline-flex items-center gap-[6px] text-text-2 text-[12.5px] hover:text-text"
          summary={
            <>
              <Icon name="chevron" size={12} class="text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />
              {more ?? t("ob.more", { x: opt.map((f) => f.label.replace(/（.*）|\(.*\)/, "").trim()).join(t("set.sum.sep")) })}
            </>
          }
        >
          <div class="mt-[10px]">
            <FieldList fields={opt} get={get} set={set} />
          </div>
        </Disclosure>
      )}
    </>
  );
}

function FieldList({ fields, get, set }: { fields: Plugin["fields"]; get: Get; set: Set }) {
  return (
    <div class="grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-x-4 gap-y-[14px]">
      {fields.map((f) => f.kind === "bool" ? (
        <div key={f.key} class="col-span-full flex items-center justify-between gap-4 py-[6px]">
          <div class="flex flex-col gap-[2px] min-w-0">
            <span class="text-text text-[13px] font-medium">{f.label}</span>
            {f.help && <span class="text-text-2 text-[12px]">{f.help}</span>}
          </div>
          <Switch on={!!get(f.key)} onChange={(v) => set(f.key, v)} label={f.label} />
        </div>
      ) : (
        <Field key={f.key} label={f.label} help={f.help} class="grid! row-span-3 grid-rows-subgrid gap-y-[5px]! content-start">
          {f.kind === "select" ? <Select value={String(get(f.key) ?? "")} options={f.options} onChange={(v) => set(f.key, v)} />
            : f.kind === "password"
              ? <SecretInput value={String(get(f.key) ?? "")} placeholder={f.placeholder} onInput={(v) => set(f.key, v)} address={isAddress(f)} />
              : <TextInput type={f.kind === "number" ? "number" : "text"} mono
                value={(get(f.key) as string) ?? ""} placeholder={f.placeholder} onInput={(v) => set(f.key, f.kind === "number" ? Number(v) : v)} />}
        </Field>
      ))}
    </div>
  );
}

export function Setup() {
  const { draft, edit, catalog, ov, reloadConfig, refresh, toast } = useStore();
  const [step, setStep] = useState(0);
  const [checks, setChecks] = useState<Check[] | null>(null);
  const [checking, setChecking] = useState(false);
  const [msg, setMsg] = useState<{ tone: "good" | "bad" | "info"; text: string } | null>(null);
  const [autostart, setAutostart] = useState(true);

  useEffect(() => {
    edit((c) => {
      c.language = lang();
      if (!activeChannels(c).length) { c.notify.channels = ["system"]; c.notify.channel = "none"; }
      if (!c.forges?.length) c.forges = [{ id: "github", kind: "github", url: "", enabled: true, token: "" }];
    });
  }, []);
  const accKind = draft.forges?.[0]?.kind;
  useEffect(() => { checkRun.current++; setChecks(null); setMsg(null); setChecking(false); }, [step, accKind, enabledEngines(draft)[0]]);

  const forges = catalog.filter((p) => p.kind === "forge");
  const engines = catalog.filter((p) => p.kind === "engine");
  const channels = catalog.filter((p) => p.kind === "notify");
  const acc = draft.forges?.[0];
  const forge = forges.find((p) => p.id === acc?.kind) ?? forges[0];
  const engine = engines.find((p) => p.id === enabledEngines(draft)[0]) ?? engines[0];

  const checkRun = useRef(0);
  const [quick, setQuick] = useState(false);
  const runCheck = async (f: () => Promise<Check[]>, isQuick = false) => {
    const me = ++checkRun.current;
    setQuick(isQuick);
    setChecking(true); setChecks(null); setMsg(null);
    try { const r = await f(); if (me === checkRun.current) setChecks(r); }
    catch (e) { if (me === checkRun.current) setMsg({ tone: "bad", text: errText(e) }); }
    finally { if (me === checkRun.current) setChecking(false); }
  };
  const engineReady = !!engine && engine.fields.every((f) => f.optional || f.kind === "bool" || f.secret || !!getPath(draft, f.key));
  useEffect(() => {
    if (step === 1 && engine && engineReady) runCheck(() => api.checkPlugin(draft, "engine", engine.id, [], false), true);
  }, [step, engine?.id]);
  useEffect(() => {
    if (step === 0 && acc?.token) runCheck(() => api.checkPlugin(draft, "forge", acc.id));
  }, [step, acc?.id]);
  const allOk = checks?.every((c) => c.ok);
  const quickNote = step === 1 && engine?.id.startsWith("ext:") ? "ck.installed_only"
    : step === 1 && engine?.id === "antigravity" ? "ck.agy_unchecked"
    : step === 1 && engine?.id === "kimi" ? "ck.kimi_unchecked"
    : quick && engine?.id === "claude" ? "ck.installed" : "ck.all_ok";

  const steps = [t("ob.s1"), t("ob.s2"), t("ob.s3")];
  return (
    <div class="grid grid-cols-[296px_1fr] max-[760px]:grid-cols-1 h-full">
      <div class="flex flex-col gap-[10px] px-[26px] pt-[14px] pb-[26px] bg-pane-list border-r border-border max-[760px]:hidden">
        <div class="flex items-center gap-[10px] font-semibold text-[16px] tracking-[-0.02em] pb-[14px]">
          <img src="./logo.svg" alt="" class="w-7 h-7 rounded-sm" />Nod
        </div>
        <h1 class="text-[20px]">{t("ob.welcome")}</h1>
        <p class="text-text-2">{t("ob.intro")}</p>
        <ol class="list-none p-0 mt-4 mb-0 flex flex-col gap-1">
          {steps.map((s, i) => {
            const current = i === step;
            const done = i < step;
            return (
              <li
                key={s}
                class={cx(
                  "flex items-center gap-[10px] px-[10px] py-2 rounded-[8px] border text-[13px]",
                  current
                    ? "bg-selected-bg border-border-strong text-text font-medium shadow-xs"
                    : done
                      ? "border-transparent text-text"
                      : "border-transparent text-text-2",
                )}
              >
                <span
                  class={cx(
                    "grid place-items-center w-[22px] h-[22px] rounded-full border text-[11px] font-semibold shrink-0",
                    current
                      ? "border-accent bg-accent text-accent-text"
                      : done
                        ? "border-good bg-good text-white"
                        : "border-border-strong bg-surface",
                  )}
                >
                  {done ? <Icon name="check" size={12} /> : i + 1}
                </span>
                {s}
              </li>
            );
          })}
        </ol>
        <div class="flex-1 min-h-0" />
        <Select
          value={lang()}
          options={[["zh-CN", "简体中文"], ["en", "English"]]}
          class="w-auto self-start"
          onChange={(v) => { setLang(v); edit((c: Config) => { c.language = v; }); }}
        />
      </div>

      <div class="flex flex-col min-h-0 bg-bg">
        <div class="flex-1 overflow-y-auto px-9 max-[760px]:p-5 py-6 flex flex-col gap-[14px] gutter-stable [&>*]:max-w-[700px] [&>*]:w-full">
          {step === 0 && <>
            <h2 class="text-[18px]">{t("ob.s1")}</h2>
            {ov.old_install && <Note>{t("ob.old")} <Button small onClick={async () => {
              try { const r = await api.importOld(); toast(r.join(" · ")); await reloadConfig(); await refresh(); }
              catch (e) { setMsg({ tone: "bad", text: errText(e) }); }
            }}>{t("btn.import")}</Button></Note>}
            <div class="flex flex-col gap-2">
              {forges.map((p) => <Choice key={p.id} p={p} selected={forge?.id === p.id} onPick={() => edit((c) => {
                c.forges = [{ id: p.id.replace("ext:", ""), kind: p.id, url: "", enabled: true, token: "" }];
              })}>{forge?.id === p.id && acc && (p.id === "github"
                ? <>
                  <GithubSignIn account={acc} usingToken={!!acc.token} onSignedIn={() => runCheck(() => api.checkPlugin(draft, "forge", acc.id))}
                    onSession={(on) => { if (on) runCheck(() => api.checkPlugin(draft, "forge", acc.id)); }} />
                  <PluginFields p={p} more={t("ob.gh_more")} openIfSet get={(k) => getPath(acc, k)} set={(k, v) => edit((c) => setPath(c.forges![0], k, v))} />
                </>
                : <PluginFields p={p} get={(k) => getPath(acc, k)} set={(k, v) => edit((c) => setPath(c.forges![0], k, v))} />)}</Choice>)}
            </div>
            <div class="flex gap-[10px] items-center flex-wrap">
              <Button icon="check" busy={checking} onClick={() => runCheck(() => api.checkPlugin(draft, "forge", acc!.id))}>{t("btn.check")}</Button>
            </div>
          </>}

          {step === 1 && <>
            <h2 class="text-[18px]">{t("ob.s2")}</h2>
            <div class="flex flex-col gap-2">
              {engines.map((p) => <Choice key={p.id} p={p} selected={engine?.id === p.id} onPick={() => edit((c) => { c.review.engines = [p.id]; })}>
                <PluginFields p={p} get={(k) => getPath(draft, k)} set={(k, v) => edit((c) => setPath(c, k, v))} />
              </Choice>)}
            </div>
            <div class="flex gap-[10px] items-center flex-wrap">
              <Button icon="check" busy={checking} onClick={() => runCheck(() => api.checkPlugin(draft, "engine", engine.id))}>{t("btn.check")}</Button>
              {checking ? <span class="text-text-2 text-[12px]">{t(!quick && engine?.id === "claude" ? "ck.running" : "ck.running_quick")}</span> : null}
            </div>
          </>}

          {step === 2 && <>
            <h2 class="text-[18px]">{t("ob.s3")}</h2>
            <div class="flex flex-col gap-2">
              {channels.map((p) => {
                const on = activeChannels(draft).includes(p.id);
                return <Choice key={p.id} multi p={p} selected={on} onPick={() => edit((c) => {
                  const cur = activeChannels(c).filter((x) => x !== p.id);
                  c.notify.channels = on ? cur : [...cur, p.id]; c.notify.channel = "none";
                })}><PluginFields p={p} get={(k) => getPath(draft, k)} set={(k, v) => edit((c) => setPath(c, k, v))} /></Choice>;
              })}
            </div>
            <div class="flex gap-[10px] items-center flex-wrap">
              {activeChannels(draft).map((ch) => (
                <Button key={ch} small icon="bell" onClick={async () => {
                  try { await api.testChannel(draft, ch); setMsg({ tone: "good", text: t("btn.sent") }); }
                  catch (e) { setMsg({ tone: "bad", text: errText(e) }); }
                }}>{t("btn.test")} · {catalog.find((p) => p.id === ch)?.name ?? ch}</Button>
              ))}
            </div>
            <label class="mt-[6px] inline-flex items-center gap-[10px] cursor-pointer w-fit!"><Switch on={autostart} onChange={setAutostart} /><span>{t("ob.autostart")}</span></label>
          </>}

          {checks && (
            <div class="bg-surface border border-border rounded-md px-[14px] py-2 shadow-card">
              {allOk && <Note tone="good">{t(quickNote)}</Note>}
              <Checks checks={checks} />
            </div>
          )}
          {msg && msg.tone !== "bad" && <Note tone={msg.tone}>{msg.text}</Note>}
        </div>

        <footer class="shrink-0 flex gap-2 items-center px-9 max-[760px]:px-5 py-3 border-t border-border bg-topbar">
          {step > 0 && <Button kind="quiet" onClick={() => setStep(step - 1)}>{t("btn.back")}</Button>}
          <div class="flex-1 min-w-0">
            {msg?.tone === "bad" && (
              <div class="flex gap-[6px] items-start text-bad text-[12px] whitespace-pre-wrap max-h-16 overflow-y-auto">
                <Icon name="alert" class="mt-[2px]" /> <span>{msg.text}</span>
              </div>
            )}
          </div>
          {step < 2 && <Button kind={allOk ? "primary" : "ghost"} onClick={() => setStep(step + 1)}>{allOk ? t("btn.next") : t("btn.skip")}</Button>}
          {step === 2 && <Button kind="primary" onClick={async () => {
            setMsg(null);
            try {
              await api.save(draft);
              await api.autostart(autostart).catch(() => {});
              await reloadConfig(); await refresh();
            } catch (e) { setMsg({ tone: "bad", text: errText(e) }); }
          }}>{t("ob.finish")}</Button>}
        </footer>
      </div>
    </div>
  );
}
