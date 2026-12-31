// GitHub sign-in (device flow): used by the plugins page (a GitHub account) and the first-run setup.
import { useEffect, useRef, useState } from "preact/hooks";
import { api, type Account, type DeviceCode, type GithubSession } from "../api";
import { t } from "../i18n";
import { Button, Note, StatusDot, errText } from "../ui";

/** Sign in with Nod's OAuth App: show a one-time code, open github.com/login/device, poll until the user approves.
 *  Same flow as GitHub Desktop and the GitHub CLI; nothing to paste back into Nod. */
export function GithubSignIn({ account, usingToken, onSignedIn, onSession }: {
  account: Account; usingToken: boolean; onSignedIn?: () => void; onSession?: (signedIn: boolean) => void;
}) {
  const [session, setSession] = useState<GithubSession | null>(null);
  const [code, setCode] = useState<DeviceCode | null>(null);
  const [copied, setCopied] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // bumping the run id stops an older polling loop (cancel, a new attempt, or leaving the page)
  const run = useRef(0);
  const key = `${account.id}|${account.url}|${String(account.settings?.client_id ?? "")}`;

  const refresh = () => api.githubSession(account).then((s) => { setSession(s); onSession?.(s.signed_in); }).catch((e) => setErr(errText(e)));
  // a new address or client ID is a different sign-in: stop a pending one and show the code screen no longer
  useEffect(() => { refresh(); return () => { run.current++; setCode(null); setBusy(false); }; }, [key]);

  const copy = (text: string) => navigator.clipboard?.writeText(text).then(() => setCopied(true)).catch(() => {});

  const start = async () => {
    setErr(null); setBusy(true); setCopied(false);
    const me = ++run.current;
    try {
      const d = await api.githubLoginStart(account);
      if (me !== run.current) return;
      setCode(d);
      copy(d.user_code);
      api.url(d.verification_uri);
      let wait = Math.max(d.interval, 1);
      const until = Date.now() + d.expires_in * 1000;
      let failures = 0;
      let settled = false;
      while (me === run.current && Date.now() < until) {
        await new Promise((r) => setTimeout(r, wait * 1000));
        if (me !== run.current) return;
        let r;
        try { r = await api.githubLoginPoll(account, d.device_code); failures = 0; }
        catch (e) {
          // one dropped request should not throw away a code the user may be typing in right now
          if (++failures < 4) continue;
          settled = true;
          if (me === run.current) setErr(t("gh.poll_failed") + errText(e));
          break;
        }
        // cancelled while the request was out: if GitHub finished anyway, the sign-in is stored; show the truth
        if (me !== run.current) { if (r.state === "done") refresh(); return; }
        if (r.state === "pending") continue;
        if (r.state === "slow_down") { wait = Math.max(r.interval, wait + 5); continue; }
        settled = true;
        if (r.state === "done") { setSession({ signed_in: true, login: r.login, has_client_id: true }); onSignedIn?.(); break; }
        setErr(r.state === "expired" ? t("gh.expired") : r.state === "denied" ? t("gh.denied") : r.message);
        break;
      }
      if (me === run.current && !settled && Date.now() >= until) setErr(t("gh.expired"));
    } catch (e) {
      if (me === run.current) setErr(errText(e));
    } finally {
      if (me === run.current) { setCode(null); setBusy(false); }
    }
  };
  const cancel = () => { run.current++; setCode(null); setBusy(false); };

  if (usingToken && !code) return <Note tone="info">{t("gh.using_token")}</Note>;
  if (!session) return <p class="text-text-2">…</p>;
  if (code) {
    return (
      <div class="flex flex-col gap-[10px]">
        <p class="m-0">{t("gh.enter_code")}</p>
        <div class="flex items-center gap-3">
          <code class="font-mono font-semibold text-[24px] leading-[1.2] tracking-[0.12em] px-[14px] py-2 rounded-sm bg-surface-2 border border-border select-all">{code.user_code}</code>
          <Button small icon={copied ? "check" : undefined} onClick={() => copy(code.user_code)}>{copied ? t("gh.copied") : t("gh.copy")}</Button>
        </div>
        <p class="text-text-2 text-[12px] m-0">{t("gh.waiting")}</p>
        <div class="flex gap-2 flex-wrap items-center">
          <Button small icon="external" onClick={() => api.url(code.verification_uri)}>{t("gh.reopen")}</Button>
          <Button small kind="quiet" onClick={cancel}>{t("btn.cancel")}</Button>
        </div>
      </div>
    );
  }
  return (
    <>
      {session.signed_in ? (
        <div class="flex items-center gap-[10px]">
          <StatusDot tone="good" />
          <span class="flex-1 min-w-0">{session.login ? <>{t("gh.signed_in_as")} <b>{session.login}</b></> : t("gh.signed_in")}</span>
          <Button small onClick={start} disabled={busy || !session.has_client_id}>{t("gh.switch")}</Button>
          <Button small kind="quiet" onClick={async () => { cancel(); await api.githubLogout(account).catch((e) => setErr(errText(e))); refresh(); }}>{t("gh.sign_out")}</Button>
        </div>
      ) : !session.has_client_id ? (
        <Note tone="warn">{t("gh.no_client_id")}</Note>
      ) : (
        <>
          <Button kind="primary" icon="key" busy={busy} onClick={start}>{t("gh.sign_in")}</Button>
          <p class="text-text-2 text-[12px]">{t("gh.sign_in_help")}</p>
        </>
      )}
      {err && <Note tone="bad">{err}</Note>}
    </>
  );
}
