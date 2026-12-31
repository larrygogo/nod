// An API engine's picture, made like a group picture in a chat app: up to two characters on a colour (solid or
// outlined), or an uploaded image. Kept in the engine's settings (`avatar`), shrunk to 96 px.
import { useRef, useState } from "preact/hooks";
import type { Avatar } from "../api";
import { AVATAR_COLORS, AvatarTile, Icon, avatarText } from "../icons";
import { t } from "../i18n";
import { Button, Chip, Dialog, Field, LinkButton, Note, TextInput, cx } from "../ui";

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
        <span class="flex-1 min-w-0" />
        <Button kind="quiet" onClick={() => onClose()}>{t("btn.cancel")}</Button>
        <Button kind="primary" onClick={() => onClose({ ...a, text: avatarText(a.text ?? "") })}>{t("btn.save")}</Button>
      </>}>
      <div class="flex gap-6 items-start max-[560px]:flex-col max-[560px]:items-center">
        <div class="relative flex flex-col items-center gap-[10px] shrink-0 [&>*:first-child]:shadow-[0_2px_10px_rgb(0_0_0/0.18)]">
          <AvatarTile avatar={a} name={name} size={SIZE} />
          <button
            type="button"
            aria-label={t("av.upload")}
            title={t("av.upload")}
            onClick={() => file.current?.click()}
            class="absolute left-[70px] top-[68px] w-[30px] h-[30px] rounded-full grid place-items-center cursor-pointer bg-surface text-text-2 border-0 shadow-[0_0_0_1px_var(--border),0_1px_4px_rgb(0_0_0/0.25)] hover:text-text"
          >
            <Icon name="camera" size={15} />
          </button>
          <input ref={file} type="file" accept="image/*" hidden onChange={async (e) => {
            const f = (e.target as HTMLInputElement).files?.[0];
            (e.target as HTMLInputElement).value = "";
            if (!f) return;
            try { setErr(null); put({ image: await shrink(f) }); } catch { setErr(t("av.bad_image")); }
          }} />
          {a.image && <LinkButton small onClick={() => put({ image: "" })}>{t("av.remove_image")}</LinkButton>}
        </div>
        <div class="flex-1 min-w-0 flex flex-col gap-[14px]">
          <Field label={t("av.text")} as="div">
            {picks.length > 0 && (
              <div class="flex gap-[6px] flex-wrap">
                {picks.map((x) => (
                  <Chip key={x} active={a.text === x} onClick={() => put({ text: x, image: "" })}>{x}</Chip>
                ))}
              </div>
            )}
            <TextInput value={a.text ?? ""} placeholder={t("av.text_ph")} onInput={(v) => put({ text: avatarText(v), image: "" })} />
          </Field>
          <Field label={t("av.style")} as="div">
            <div class="flex gap-[10px]" role="radiogroup" aria-label={t("av.style")}>
              {(["solid", "outline"] as const).map((s) => (
                <button
                  key={s}
                  type="button"
                  role="radio"
                  aria-checked={style === s}
                  aria-label={t(s === "solid" ? "av.solid" : "av.outline")}
                  title={t(s === "solid" ? "av.solid" : "av.outline")}
                  onClick={() => put({ style: s, image: "" })}
                  class={cx(
                    "p-[3px] border-0 bg-transparent rounded-lg cursor-pointer",
                    style === s ? "shadow-[inset_0_0_0_2px_var(--accent)]" : "shadow-[inset_0_0_0_1.5px_transparent]",
                  )}
                >
                  <AvatarTile avatar={{ ...a, image: "", style: s }} name={name} size={36} />
                </button>
              ))}
            </div>
          </Field>
          <Field label={t("av.color")} as="div">
            <div class="grid grid-cols-[repeat(auto-fill,30px)] gap-[10px]" role="radiogroup" aria-label={t("av.color")}>
              {AVATAR_COLORS.map(([k, paint]) => (
                <button
                  key={k}
                  type="button"
                  role="radio"
                  aria-checked={a.color === k}
                  aria-label={k}
                  style={{ background: paint }}
                  onClick={() => put({ color: k, image: "" })}
                  class={cx(
                    "w-[30px] h-[30px] rounded-full border-0 cursor-pointer grid place-items-center text-white",
                    a.color === k
                      ? "shadow-[0_0_0_2px_var(--surface),0_0_0_4px_var(--accent)]"
                      : "shadow-[inset_0_0_0_1px_rgb(255_255_255/0.12)]",
                  )}
                >
                  {a.color === k && <Icon name="check" size={14} />}
                </button>
              ))}
            </div>
          </Field>
          {err && <Note tone="bad">{err}</Note>}
        </div>
      </div>
    </Dialog>
  );
}
