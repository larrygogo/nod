// 16 px line icons (1.75 stroke, currentColor), drawn for Nod in the Lucide style.
import type { JSX } from "preact";
import { brandMarks } from "./brands";
import type { Avatar } from "./bindings";
import { cx } from "./ui";

const paths: Record<string, JSX.Element> = {
  home: <><path d="M3 10.2a2 2 0 0 1 .7-1.5l7-5.9a2 2 0 0 1 2.6 0l7 5.9a2 2 0 0 1 .7 1.5V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /><path d="M9 21v-7a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v7" /></>,
  pr: <><circle cx="18" cy="18" r="3" /><circle cx="6" cy="6" r="3" /><path d="M13 6h3a2 2 0 0 1 2 2v7" /><path d="M6 9v12" /></>,
  "pr-add": <><circle cx="6" cy="6" r="3" /><path d="M6 9v12" /><path d="M13 6h3a2 2 0 0 1 2 2v3" /><path d="M18 15v6M15 18h6" /></>,
  list: <><path d="M8 6h13M8 12h13M8 18h13" /><path d="M3 6h.01M3 12h.01M3 18h.01" stroke-width="2.25" /></>,
  puzzle: <><rect width="7" height="7" x="14" y="3" rx="1.5" /><path d="M10 21V8a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-5a1 1 0 0 0-1-1H3" /></>,
  settings: <><circle cx="12" cy="12" r="3" /><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z" /></>,
  // play and pause: Lucide v1.8.0, Copyright (c) Lucide Icons and Contributors, ISC License (https://lucide.dev/license)
  play: <path d="M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z" fill="currentColor" />,
  pause: <><rect x="14" y="3" width="5" height="18" rx="1" fill="currentColor" /><rect x="5" y="3" width="5" height="18" rx="1" fill="currentColor" /></>,
  eye: <><path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z" /><circle cx="12" cy="12" r="3" /></>,
  "eye-off": <><path d="M3 3l18 18" /><path d="M10.6 5.1A10.4 10.4 0 0 1 12 5c6.4 0 10 7 10 7a17 17 0 0 1-3.2 4.1M6.6 6.6C3.9 8.4 2 12 2 12s3.6 7 10 7a9.8 9.8 0 0 0 5.4-1.6" /><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2" /></>,
  download: <><path d="M12 4v11M7 10l5 5 5-5" /><path d="M5 20h14" /></>,
  upload: <><path d="M12 15V4M7 9l5-5 5 5" /><path d="M5 20h14" /></>,
  refresh: <><path d="M20 11a8 8 0 0 0-14.9-3M4 13a8 8 0 0 0 14.9 3" /><path d="M4 4v4h4M20 20v-4h-4" /></>,
  external: <><path d="M14 4h6v6M20 4l-9 9" /><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" /></>,
  grip: <><circle cx="9" cy="6" r="1.2" /><circle cx="15" cy="6" r="1.2" /><circle cx="9" cy="12" r="1.2" /><circle cx="15" cy="12" r="1.2" /><circle cx="9" cy="18" r="1.2" /><circle cx="15" cy="18" r="1.2" /></>,
  copy: <><rect width="13" height="13" x="8" y="8" rx="2" /><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3" /></>,
  search: <><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" /></>,
  check: <path d="m5 12.5 4.5 4.5L19 7.5" />,
  camera: <><path d="M4 8.5A1.5 1.5 0 0 1 5.5 7h2.2l1.5-2h5.6l1.5 2h2.2A1.5 1.5 0 0 1 20 8.5v9a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 4 17.5z" /><circle cx="12" cy="12.75" r="3.25" /></>,
  "check-circle": <><circle cx="12" cy="12" r="9" /><path d="m8.8 12.2 2.2 2.2 4.4-4.6" /></>,
  x: <path d="M6 6l12 12M18 6 6 18" />,
  alert: <><path d="M10.3 3.8 2.4 17.5a2 2 0 0 0 1.7 3h15.8a2 2 0 0 0 1.7-3L13.7 3.8a2 2 0 0 0-3.4 0z" /><path d="M12 9.5v4M12 17h.01" /></>,
  info: <><circle cx="12" cy="12" r="9" /><path d="M12 11v5M12 7.5h.01" /></>,
  chevron: <path d="m9 6 6 6-6 6" />,
  "arrow-right": <><path d="M5 12h14" /><path d="m13 6 6 6-6 6" /></>,
  more: <><circle cx="5" cy="12" r="1.4" fill="currentColor" stroke="none" /><circle cx="12" cy="12" r="1.4" fill="currentColor" stroke="none" /><circle cx="19" cy="12" r="1.4" fill="currentColor" stroke="none" /></>,
  plus: <path d="M12 5v14M5 12h14" />,
  filter: <path d="M4 6h16M7 12h10M10 18h4" />,
  // an empty slot: keeps menu labels aligned next to the one item that has a check
  blank: <></>,
  trash: <><path d="M4 7h16M10 11v6M14 11v6" /><path d="M6 7l1 13h10l1-13M9 7V4h6v3" /></>,
  folder: <path d="M3 6a1 1 0 0 1 1-1h5l2 2h9a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z" />,
  bell: <><path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z" /><path d="M10 20.5a2 2 0 0 0 4 0" /></>,
  inbox: <><polyline points="22 12 16 12 14 15 10 15 8 12 2 12" /><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z" /></>,
  hand: <><circle cx="12" cy="12" r="9" /><path d="M12 8v4M12 16h.01" /></>,
  shield: <><path d="M12 3 4.5 6v5.5c0 4.5 3.2 8.2 7.5 9.5 4.3-1.3 7.5-5 7.5-9.5V6z" /><path d="m9 12 2.2 2.2L15.5 10" /></>,
  file: <><path d="M14 3H6a1 1 0 0 0-1 1v16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8z" /><path d="M14 3v5h5" /></>,
  globe: <><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18" /></>,
  rules: <><path d="M4 6h10M4 12h7M4 18h10" /><path d="m16 9 3 3-3 3" /></>,
  key: <><circle cx="8" cy="15" r="4" /><path d="m11 12 9-9M17 6l3 3M15 8l2 2" /></>,
  // a plug: any OpenAI-compatible endpoint, no brand of its own
  api: <><path d="M12 22v-5" /><path d="M9 8V2M15 8V2" /><path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8z" /></>,
};

export function Icon({ name, size = 16, class: cls }: { name: keyof typeof paths | string; size?: number; class?: string }) {
  return (
    <svg data-icon="" class={cx("shrink-0 align-[-0.125em]", cls)} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor"
      stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      {paths[name] ?? paths.info}
    </svg>
  );
}

/** Brands drawn in the text colour: their official mark is black (or too dark to read on the dark theme). */
const inkBrands = new Set(["github", "openai", "slack", "kimi"]);

/** A service's official mark (see brands.ts). Small: the bare mark, centred on the text line like an icon.
 *  Larger: the mark in its brand colour on a neutral tile, so every brand sits on the same surface. */
function BrandMark({ icon, size }: { icon: string; size: number }) {
  const m = brandMarks[icon];
  const color = inkBrands.has(icon) ? "var(--text)" : m.color;
  const glyph = (s: number) => m.img
    ? <img src={m.img} width={s} height={s} alt="" draggable={false} class="block" />
    : <svg width={s} height={s} viewBox={m.viewBox ?? "0 0 24 24"} fill={color} fill-rule="evenodd" aria-hidden="true" class="block"><path d={m.path} /></svg>;
  if (size < 24) return <span class="inline-flex items-center justify-center shrink-0" style={{ width: size, height: size }}>{glyph(Math.round(size * 0.9))}</span>;
  return (
    <span class="inline-grid place-items-center shrink-0 rounded-[8px] font-bold tracking-[-0.02em] text-text bg-surface-2 inset-ring" style={{ width: size, height: size, borderRadius: Math.round(size * 0.26) }}>
      {glyph(Math.round(size * 0.56))}
    </span>
  );
}

/** Services without a published mark (Feishu, DingTalk, WeCom, …) and generic plugins: the initial in the product's
 *  colour. */
const brands: Record<string, [string, string]> = {
  github: ["#24292f", "GH"], gitee: ["#c71d23", "码"], gitea: ["#609926", "Gt"],
  claude: ["#d97757", "C"], openai: ["#10a37f", "Cx"], api: ["#6366f1", "API"],
  bell: ["#64748b", ""], feishu: ["#3370ff", "飞"], dingtalk: ["#1a7cff", "钉"], wecom: ["#2a8af7", "企"],
  slack: ["#611f69", "S"], webhook: ["#475569", "{ }"], plugin: ["#71717a", "+"], rules: ["#52525b", ""],
};

/** Brands whose colour is near black or grey: a tinted tile would be muddy, so they use the neutral surface. */
const neutral = new Set(["github", "bell", "webhook", "plugin", "rules"]);

/** The colours an API engine's picture can take: plain, then gradients (like a chat app's group pictures). */
export const AVATAR_COLORS: [string, string][] = [
  ["blue", "#3b82f6"], ["violet", "#7c7cf5"], ["sky", "#0ea5e9"], ["teal", "#0d9f8a"], ["lime", "#65a30d"],
  ["orange", "#f97316"], ["pink", "#ec4899"], ["red", "#ef4444"], ["fuchsia", "#c026d3"], ["slate", "#475569"],
  ["g-ocean", "linear-gradient(135deg, #2563eb, #06b6d4)"], ["g-dusk", "linear-gradient(135deg, #6366f1, #a855f7)"],
  ["g-mint", "linear-gradient(135deg, #0ea5e9, #10b981)"], ["g-forest", "linear-gradient(135deg, #047857, #65a30d)"],
  ["g-sunset", "linear-gradient(135deg, #f97316, #ec4899)"], ["g-candy", "linear-gradient(135deg, #ec4899, #8b5cf6)"],
  ["g-ember", "linear-gradient(135deg, #ef4444, #f59e0b)"], ["g-night", "linear-gradient(135deg, #1e293b, #475569)"],
];
const avatarPaint = (color: string) => AVATAR_COLORS.find(([k]) => k === color)?.[1] ?? AVATAR_COLORS[0][1];
/** The plain colour of a paint (a gradient's first stop), for text and rings. */
const inkOf = (paint: string) => paint.match(/#[0-9a-f]{6}/i)?.[0] ?? paint;

/** API engines with a picture of their own, by engine id: filled in by withApis (api.ts) as the settings change. */
export const engineAvatars = new Map<string, { avatar: Avatar; name: string }>();

/** Up to two characters of `text` (as people read them, so an emoji or a Chinese character counts once). */
export const avatarText = (text: string) => Array.from(text.trim()).slice(0, 2).join("");

/** An API engine's own picture: the image, or up to two characters on a colour (solid) or in a coloured ring. */
export function AvatarTile({ avatar, name, size }: { avatar: Avatar; name: string; size: number }) {
  const radius = Math.round(size * (size < 24 ? 0.28 : 0.26));
  if (avatar.image) return <img class="inline-block shrink-0 rounded-[8px]" src={avatar.image} alt="" width={size} height={size} style={{ width: size, height: size, borderRadius: radius, objectFit: "cover" }} />;
  const text = avatarText(avatar.text || Array.from(name.trim())[0]?.toUpperCase() || "A");
  const paint = avatarPaint(avatar.color ?? "");
  const n = Array.from(text).length;
  const fontSize = size * (n > 1 ? (size < 24 ? 0.42 : 0.36) : (size < 24 ? 0.6 : 0.46));
  const outline = avatar.style === "outline";
  const style = outline
    ? { width: size, height: size, borderRadius: radius, fontSize, color: inkOf(paint), boxShadow: `inset 0 0 0 ${size < 24 ? 1.25 : 1.5}px ${inkOf(paint)}`, background: "transparent" }
    : { width: size, height: size, borderRadius: radius, fontSize, color: "#fff", background: paint, boxShadow: "none" };
  return <span class="inline-grid place-items-center shrink-0 rounded-[8px] font-bold tracking-[-0.02em] leading-none whitespace-nowrap overflow-hidden" style={style}>{text}</span>;
}

export function Tile({ icon, size = 32, class: cls }: { icon: string; size?: number; class?: string }) {
  if (brandMarks[icon]) return <BrandMark icon={icon} size={size} />;
  // "avatar:<engine>" — an API engine with a picture of its own (see withApis in api.ts)
  const own = icon.startsWith("avatar:") ? engineAvatars.get(icon.slice(7)) : undefined;
  if (own) return <AvatarTile avatar={own.avatar} name={own.name} size={size} />;
  // "letter:X" — a named API engine: its initial in the API colour (see withApis in api.ts)
  const letter = icon.startsWith("letter:") ? icon.slice(7) : null;
  const [c, txt] = letter ? [(brands.api ?? brands.plugin)[0], letter] : brands[icon] ?? brands.plugin;
  // Below 24px a pale tile with same-hue ink drops under ~8px text and reads as a broken placeholder:
  // small tiles switch to a solid fill with white ink and a larger letter, like a favicon.
  const small = size < 24;
  // the API engine has no brand: small, a bare plug in its colour, like the brand marks it sits beside
  if (small && icon === "api") return <span class={cx("inline-flex items-center justify-center shrink-0", cls)} style={{ width: size, height: size, color: c }}><Icon name="api" size={Math.round(size * 0.95)} /></span>;
  // a drawn glyph without a brand (the system notification's bell): small, bare in the text colour — a solid tile
  // of the text colour reads as a white box on the dark theme
  if (small && (icon === "bell" || icon === "rules")) return <span class={cx("inline-flex items-center justify-center shrink-0", cls)} style={{ width: size, height: size, color: "var(--text-2)" }}><Icon name={icon} size={Math.round(size * 0.95)} /></span>;
  const ratio = small ? [0.62, 0.48, 0.36][Math.min(txt.length, 3) - 1] ?? 0.36 : txt.length > 2 ? 0.3 : 0.4;
  const isNeutral = !letter && (neutral.has(icon) || !brands[icon]);
  const style = { "--c": c, width: size, height: size, fontSize: size * ratio, borderRadius: Math.round(size * (small ? 0.28 : 0.26)) } as unknown as JSX.CSSProperties;
  return (
    <span
      class={cx(
        "inline-grid place-items-center shrink-0 rounded-[8px] font-bold",
        small ? "tracking-[-0.04em] shadow-none" : "tracking-[-0.02em]",
        isNeutral
          ? (small ? "text-surface bg-text" : "text-text bg-surface-2 inset-ring")
          : (small ? "text-white bg-[var(--c)]" : "tile-tinted"),
        cls,
      )}
      style={style}
    >
      {icon === "bell" || icon === "rules" || icon === "api" ? <Icon name={icon} size={size * 0.55} /> : txt}
    </span>
  );
}
