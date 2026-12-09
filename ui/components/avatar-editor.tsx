// An API engine's picture, made like a group picture in a chat app: up to two characters on a colour (solid or
// outlined), or an uploaded image. Kept in the engine's settings (`avatar`), shrunk to 96 px.
import { useRef, useState } from "preact/hooks";
import type { Avatar } from "../api";
import { AVATAR_COLORS, AvatarTile, Icon, avatarText } from "../icons";
import { t } from "../i18n";
import { Button, Dialog, Note, TextInput } from "../ui";

const SIZE = 96;

/** The image shrunk and cropped to a 96 px square, as a data: URL (WebP when the webview can write it). */
async function shrink(file: File): Promise<string> {
  const url = URL.createObjectURL(file);
  try {
    const img = await new Promise<HTMLImageElement>((ok, bad) => { const i = new Image(); i.onload = () => ok(i); i.onerror = bad; i.src = url; });
    const c = document.createElement("canvas");
    c.width = c.height = SIZE;
    const side = Math.min(img.naturalWidth, img.naturalHeight);
    c.getContext("2d")!.drawImage(img, (img.naturalWidth - side) / 2, (img.naturalHeight - side) / 2, side, side, 0, 0, SIZE, SIZE);
    const webp = c.toDataURL("image/webp", 0.85);
    return webp.startsWith("data:image/webp") ? webp : c.toDataURL("image/png");
  } finally {
    URL.revokeObjectURL(url);
  }
}

/** `onClose(avatar)`: saved (null = back to the initial), `undefined` = cancelled. */
export function AvatarEditor({ name, value, onClose }: { name: string; value: Avatar | null | undefined; onClose: (a?: Avatar | null) => void }) {
  const [a, setA] = useState<Avatar>({ text: "", style: "solid", color: "blue", image: "", ...(value ?? {}) });
  const [err, setErr] = useState<string | null>(null);
  const file = useRef<HTMLInputElement>(null);
  const put = (patch: Partial<Avatar>) => setA((x) => ({ ...x, ...patch }));
  // quick picks from the name: its initial, its first two characters
  const chars = Array.from(name.trim());
  const picks = [...new Set([chars[0]?.toUpperCase(), chars.slice(0, 2).join("")].filter((x): x is string => !!x?.trim()))];
  const style = a.style || "solid";
  return (
    <Dialog title={t("av.edit")} onClose={() => onClose()}
      footer={<>
        <Button kind="quiet" onClick={() => onClose(null)}>{t("av.reset")}</Button>
        <span class="grow" />
        <Button kind="quiet" onClick={() => onClose()}>{t("btn.cancel")}</Button>
        <Button kind="primary" onClick={() => onClose({ ...a, text: avatarText(a.text ?? "") })}>{t("btn.save")}</Button>
      </>}>
      <div class="avatar-editor">
        <div class="avatar-preview">
          <AvatarTile avatar={a} name={name} size={SIZE} />
          <button class="avatar-upload" aria-label={t("av.upload")} title={t("av.upload")} onClick={() => file.current?.click()}><Icon name="camera" size={15} /></button>
          <input ref={file} type="file" accept="image/*" hidden onChange={async (e) => {
            const f = (e.target as HTMLInputElement).files?.[0];
            (e.target as HTMLInputElement).value = "";
            if (!f) return;
            try { setErr(null); put({ image: await shrink(f) }); } catch { setErr(t("av.bad_image")); }
          }} />
          {a.image && <button class="link small" onClick={() => put({ image: "" })}>{t("av.remove_image")}</button>}
        </div>
        <div class="avatar-form">
          <div class="field">
            <span class="field-label">{t("av.text")}</span>
            {picks.length > 0 && <div class="avatar-picks">
              {picks.map((x) => <button key={x} class={`chip${a.text === x ? " on" : ""}`} onClick={() => put({ text: x, image: "" })}>{x}</button>)}
            </div>}
            <TextInput value={a.text ?? ""} placeholder={t("av.text_ph")} onInput={(v) => put({ text: avatarText(v), image: "" })} />
          </div>
          <div class="field">
            <span class="field-label">{t("av.style")}</span>
            <div class="avatar-swatches" role="radiogroup" aria-label={t("av.style")}>
              {(["solid", "outline"] as const).map((s) => (
                <button key={s} role="radio" aria-checked={style === s} aria-label={t(s === "solid" ? "av.solid" : "av.outline")} title={t(s === "solid" ? "av.solid" : "av.outline")}
                  class={`avatar-swatch${style === s ? " on" : ""}`} onClick={() => put({ style: s, image: "" })}>
                  <AvatarTile avatar={{ ...a, image: "", style: s }} name={name} size={36} />
                </button>
              ))}
            </div>
          </div>
          <div class="field">
            <span class="field-label">{t("av.color")}</span>
            <div class="avatar-colors" role="radiogroup" aria-label={t("av.color")}>
              {AVATAR_COLORS.map(([k, paint]) => (
                <button key={k} role="radio" aria-checked={a.color === k} aria-label={k} class={`avatar-color${a.color === k ? " on" : ""}`}
                  style={{ background: paint }} onClick={() => put({ color: k, image: "" })}>
                  {a.color === k && <Icon name="check" size={14} />}
                </button>
              ))}
            </div>
          </div>
          {err && <Note tone="bad">{err}</Note>}
        </div>
      </div>
    </Dialog>
  );
}
