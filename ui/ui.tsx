// Shared design-system primitives built on Tailwind v4 and semantic CSS tokens.
import type { ComponentChildren, JSX, Ref } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { createPortal } from "preact/compat";
import { Icon } from "./icons";
import type { Account } from "./api";
import { useStore } from "./store";
import { t } from "./i18n";

export type Tone = "muted" | "good" | "warn" | "bad" | "busy" | "info" | "merged" | "cap";

export function cx(...parts: (string | false | null | undefined)[]): string {
  return parts.filter(Boolean).join(" ");
}

export const INPUT_CLASS =
  "w-full h-8 px-[10px] rounded-sm border border-border-strong bg-surface text-text text-[13px] font-sans shadow-xs " +
  "transition-[border-color,box-shadow] duration-120 ease-ui placeholder:text-text-3 " +
  "hover:border-[color-mix(in_srgb,var(--border-strong),var(--text-3)_35%)] " +
  "focus:outline-none focus:border-accent focus:shadow-[0_0_0_3px_var(--accent-bg)] " +
  "disabled:opacity-55 disabled:cursor-not-allowed";

export const INPUT_INVALID_CLASS =
  "border-bad focus:border-bad focus:shadow-[0_0_0_3px_var(--bad-bg)]";

export const TEXTAREA_CLASS =
  "w-full px-[10px] py-[7px] rounded-sm border border-border-strong bg-surface text-text text-[13px] leading-[1.6] font-sans shadow-xs resize-y " +
  "transition-[border-color,box-shadow] duration-120 ease-ui placeholder:text-text-3 " +
  "hover:border-[color-mix(in_srgb,var(--border-strong),var(--text-3)_35%)] " +
  "focus:outline-none focus:border-accent focus:shadow-[0_0_0_3px_var(--accent-bg)]";

export const LINK_CLASS =
  "items-center gap-[3px] px-1 py-[2px] rounded-[5px] border-0 bg-transparent text-accent-fg font-sans font-medium cursor-pointer press-sm " +
  "hover:bg-accent-bg disabled:text-text-3 disabled:bg-transparent disabled:cursor-default";

export const POP_MENU_CLASS =
  "fixed z-[60] m-0 p-1 list-none max-h-[280px] overflow-auto bg-surface rounded-[9px] shadow-pop";

export const CARD_CLASS =
  "bg-surface border border-border rounded-md shadow-card";

const SPINNER_SIZES = {
  xs: "w-[10px] h-[10px] border-[1.5px]",
  sm: "w-[11px] h-[11px] border-[1.5px]",
  md: "w-[14px] h-[14px] border-2",
  lg: "w-[19px] h-[19px] border-2",
};

export function Spinner({ size = "md", class: cls }: { size?: keyof typeof SPINNER_SIZES; class?: string }) {
  return (
    <span
      class={cx(
        "inline-block rounded-full border-current border-r-transparent animate-spin-slow shrink-0",
        SPINNER_SIZES[size],
        cls,
      )}
    />
  );
}

const DOT_TONES: Record<string, string> = {
  good: "bg-good-fill",
  warn: "bg-warn-fill",
  bad: "bg-bad-fill",
  merged: "bg-merged",
  busy: "bg-transparent busy-ring animate-spin-fast w-[10px] h-[10px] -m-[1px]",
  muted: "bg-text-3",
};

const DOT_RING_TONES: Record<string, string> = {
  idle: "bg-good-fill shadow-[0_0_0_3px_var(--good-bg)]",
  reviewing: "bg-accent shadow-[0_0_0_3px_var(--accent-bg)] animate-pulse-dot",
  starting: "bg-accent shadow-[0_0_0_3px_var(--accent-bg)] animate-pulse-dot",
  error: "bg-bad-fill shadow-[0_0_0_3px_var(--bad-bg)]",
  paused: "bg-warn-fill shadow-[0_0_0_3px_var(--warn-bg)]",
  setup: "bg-warn-fill shadow-[0_0_0_3px_var(--warn-bg)]",
  good: "bg-good-fill shadow-[0_0_0_3px_var(--good-bg)]",
};

export function StatusDot({
  tone = "muted",
  ring = false,
  size = "sm",
  settled = false,
  class: cls,
  "aria-label": ariaLabel,
}: {
  tone?: string;
  ring?: boolean;
  size?: "xs" | "sm";
  settled?: boolean;
  class?: string;
  "aria-label"?: string;
}) {
  const base = size === "xs" ? "w-[7px] h-[7px]" : "w-[8px] h-[8px]";
  const color = ring ? (DOT_RING_TONES[tone] ?? "bg-text-3") : (DOT_TONES[tone] ?? "bg-text-3");
  return (
    <span
      aria-label={ariaLabel}
      class={cx("inline-block rounded-full shrink-0", tone === "busy" && !ring ? "" : base, color, settled && "opacity-70", cls)}
    />
  );
}

const STATE_TEXT_TONES: Record<string, string> = {
  good: "text-good",
  warn: "text-warn",
  bad: "text-bad",
  busy: "text-busy",
  merged: "text-merged",
  muted: "text-text-2",
  "": "text-text-2",
};

export function StateLabel({
  tone = "muted",
  children,
  class: cls,
}: {
  tone?: string;
  children: ComponentChildren;
  class?: string;
}) {
  return (
    <span class={cx("shrink-0 text-[12px] font-medium tabular-nums", STATE_TEXT_TONES[tone] ?? "text-text-2", cls)}>
      {children}
    </span>
  );
}

const SEV_TONES: Record<string, string> = {
  high: "bg-bad-bg text-bad",
  medium: "bg-warn-bg text-warn",
  low: "bg-busy-bg text-busy",
};

export function SeverityTag({
  severity,
  count,
  children,
  class: cls,
  title,
  role,
  "aria-label": ariaLabel,
}: {
  severity: string;
  count?: number;
  children: ComponentChildren;
  class?: string;
  title?: string;
  role?: JSX.AriaRole;
  "aria-label"?: string;
}) {
  return (
    <span
      title={title}
      role={role}
      aria-label={ariaLabel}
      class={cx(
        "min-w-[28px] rounded-[5px] font-semibold tabular-nums shrink-0",
        count !== undefined
          ? "inline-flex items-center gap-1 h-[21px] px-[7px] text-[12px]"
          : "inline-grid place-items-center h-[19px] px-[5px] text-[11px]",
        SEV_TONES[severity] ?? "bg-surface-2 text-text-2",
        cls,
      )}
    >
      {children}
      {count !== undefined && <b class="font-semibold tabular-nums">{count}</b>}
    </span>
  );
}

const BUTTON_KINDS = {
  primary:
    "bg-accent text-accent-text border-transparent btn-primary-shadow hover:not-disabled:bg-accent-2 active:not-disabled:bg-accent-3 [&_[data-icon]]:text-inherit",
  ghost:
    "bg-surface text-text border-border-strong shadow-xs hover:not-disabled:bg-surface-2 hover:not-disabled:border-[color-mix(in_srgb,var(--border-strong),var(--text-3)_20%)] active:not-disabled:bg-surface-3 [&_[data-icon]]:text-text-2",
  quiet:
    "bg-transparent text-text-2 border-transparent shadow-none hover:not-disabled:bg-surface-2 hover:not-disabled:text-text [&_[data-icon]]:text-text-2",
  danger:
    "bg-transparent text-bad border-transparent shadow-none hover:not-disabled:bg-bad-bg [&_[data-icon]]:text-inherit",
};

export function Button(p: {
  children?: ComponentChildren;
  onClick?: () => unknown;
  kind?: "primary" | "ghost" | "danger" | "quiet";
  icon?: string;
  busy?: boolean;
  disabled?: boolean;
  small?: boolean;
  iconOnly?: boolean;
  title?: string;
  type?: "button" | "submit" | "reset";
  class?: string;
  "aria-label"?: string;
}) {
  const [running, setRunning] = useState(false);
  const busy = p.busy || running;
  const kind = p.kind ?? "ghost";
  return (
    <button
      type={p.type ?? "button"}
      disabled={p.disabled || busy}
      title={p.title}
      aria-label={p["aria-label"]}
      class={cx(
        "inline-flex items-center justify-center gap-[6px] rounded-sm border font-sans font-medium cursor-pointer whitespace-nowrap press-sm",
        "disabled:opacity-50 disabled:cursor-default",
        p.small ? "h-7 text-[12px]" : "h-8 text-[13px]",
        p.iconOnly ? (p.small ? "w-[30px] px-0" : "w-7 px-0") : (p.small ? "px-[10px]" : "px-3"),
        BUTTON_KINDS[kind],
        p.class,
      )}
      onClick={async () => {
        const r = p.onClick?.();
        if (r instanceof Promise) {
          setRunning(true);
          try { await r; } finally { setRunning(false); }
        }
      }}
    >
      {busy ? <Spinner size={p.small ? "sm" : "md"} /> : p.icon && <Icon name={p.icon} />}
      {p.children !== undefined && p.children !== null && <span>{p.children}</span>}
    </button>
  );
}

export function IconButton({
  icon,
  size,
  label,
  title,
  disabled,
  active,
  mobileOnly,
  class: cls,
  onClick,
  children,
}: {
  icon?: string;
  size?: number;
  label?: string;
  title?: string;
  disabled?: boolean;
  active?: boolean;
  mobileOnly?: boolean;
  class?: string;
  onClick?: (e: JSX.TargetedMouseEvent<HTMLButtonElement>) => void;
  children?: ComponentChildren;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={title ?? label}
      disabled={disabled}
      onClick={onClick}
      class={cx(
        mobileOnly ? "hidden max-[760px]:inline-grid" : "inline-grid",
        "place-items-center w-7 h-7 p-0 border-0 rounded-sm bg-transparent cursor-pointer press-sm shrink-0",
        active ? "text-accent-fg bg-accent-bg" : "text-text-2 hover:bg-surface-2 hover:text-text",
        "disabled:opacity-35 disabled:cursor-not-allowed disabled:bg-transparent",
        cls,
      )}
    >
      {children ?? (icon && <Icon name={icon} size={size} />)}
    </button>
  );
}

export function LinkButton({
  children,
  small,
  mono,
  disabled,
  mobileOnly,
  title,
  class: cls,
  onClick,
  "aria-label": ariaLabel,
  "aria-busy": ariaBusy,
  "aria-expanded": ariaExpanded,
}: {
  children: ComponentChildren;
  small?: boolean;
  mono?: boolean;
  disabled?: boolean;
  mobileOnly?: boolean;
  title?: string;
  class?: string;
  onClick?: (e: JSX.TargetedMouseEvent<HTMLButtonElement>) => void;
  "aria-label"?: string;
  "aria-busy"?: boolean;
  "aria-expanded"?: boolean;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      title={title}
      aria-label={ariaLabel}
      aria-busy={ariaBusy}
      aria-expanded={ariaExpanded}
      onClick={onClick}
      class={cx(mobileOnly ? "hidden max-[760px]:inline-flex" : "inline-flex", LINK_CLASS, small && "text-[12px]", mono && "font-mono", cls)}
    >
      {children}
    </button>
  );
}

const CHIP_TONES = {
  neutral: "bg-surface-2 border-border hover:bg-surface-3",
  warn: "bg-warn-bg border-warn/22 hover:bg-[color-mix(in_srgb,var(--warn)_18%,var(--surface))]",
  busy: "bg-busy-bg border-busy/20 [&_span]:text-busy [&_[data-icon]]:text-busy",
};

export function Chip({
  tone = "neutral",
  active,
  title,
  class: cls,
  onClick,
  children,
}: {
  tone?: keyof typeof CHIP_TONES;
  active?: boolean;
  title?: string;
  class?: string;
  onClick?: () => void;
  children: ComponentChildren;
}) {
  return (
    <button
      type="button"
      title={title}
      onClick={onClick}
      class={cx(
        "inline-flex items-center gap-[6px] h-[27px] max-w-full px-[10px] border rounded-full font-sans text-[12px] text-text cursor-pointer press-sm",
        CHIP_TONES[tone],
        active && "bg-[color-mix(in_srgb,var(--accent)_18%,var(--surface-2))] text-text",
        cls,
      )}
    >
      {children}
    </button>
  );
}

const BADGE_TONES: Record<string, string> = {
  good: "bg-good-bg text-good border-transparent",
  warn: "bg-warn-bg text-warn border-transparent",
  bad: "bg-bad-bg text-bad border-transparent",
  busy: "bg-busy-bg text-busy border-transparent",
  info: "bg-busy-bg text-busy border-transparent",
  merged: "bg-merged-bg text-merged border-transparent",
  cap: "bg-surface-2 text-text-2 border-border",
  muted: "bg-surface-2 text-text-2 border-border",
};

export function Badge({ tone = "muted", children, class: cls }: { tone?: string; children: ComponentChildren; class?: string }) {
  return (
    <span
      class={cx(
        "inline-flex items-center h-5 px-[7px] rounded-[5px] border text-[11.5px] font-medium whitespace-nowrap tabular-nums",
        BADGE_TONES[tone] ?? BADGE_TONES.muted,
        cls,
      )}
    >
      {children}
    </span>
  );
}

export function Switch({
  on,
  onChange,
  label,
  disabled,
}: {
  on: boolean;
  onChange: (v: boolean) => void;
  label?: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!on)}
      class={cx(
        "relative w-[34px] h-5 rounded-full border-0 cursor-pointer shrink-0 p-0 press-sm",
        "transition-colors duration-140 ease-ui disabled:opacity-55 disabled:cursor-not-allowed",
        on ? "bg-accent" : "bg-border-strong",
      )}
    >
      <span
        class={cx(
          "absolute top-[2px] left-[2px] w-4 h-4 rounded-full bg-white shadow-[0_1px_2px_rgba(0,0,0,0.22)]",
          "transition-transform duration-220 ease-spring",
          on && "translate-x-[14px]",
        )}
      />
    </button>
  );
}

const CARD_PADDING = {
  default: "px-[18px] py-4",
  compact: "p-1",
  none: "",
};

export function Card({
  children,
  class: cls,
  padding = "default",
}: {
  children: ComponentChildren;
  class?: string;
  padding?: keyof typeof CARD_PADDING;
}) {
  return <section class={cx(CARD_CLASS, CARD_PADDING[padding], cls)}>{children}</section>;
}

const BANNER_TONES = {
  bad: "bg-bad-bg border-bad/22 [&>[data-icon]]:text-bad",
  warn: "bg-warn-bg border-warn/24 [&>[data-icon]]:text-warn",
};

export function Banner({ tone, children, class: cls }: { tone: "bad" | "warn"; children: ComponentChildren; class?: string }) {
  return (
    <div class={cx("flex items-center gap-3 px-[14px] py-3 rounded-md border text-pretty [&>[data-icon]]:shrink-0 [&>[data-icon]]:self-start [&>[data-icon]]:mt-[2px]", BANNER_TONES[tone], cls)}>
      {children}
    </div>
  );
}

export function Disclosure({
  id,
  open,
  onToggle,
  summary,
  children,
  class: cls,
  summaryClass,
  dataTask,
  dataRound,
}: {
  id?: string;
  open?: boolean;
  onToggle?: (open: boolean) => void;
  summary: ComponentChildren;
  children: ComponentChildren;
  class?: string;
  summaryClass?: string;
  dataTask?: string;
  dataRound?: string;
}) {
  return (
    <details
      id={id}
      open={open}
      data-task={dataTask}
      data-round={dataRound}
      class={cx("group", cls)}
      onToggle={onToggle ? (e) => onToggle((e.currentTarget as HTMLDetailsElement).open) : undefined}
    >
      <summary class={cx("summary-clean cursor-pointer", summaryClass)}>{summary}</summary>
      {children}
    </details>
  );
}

/** A note most people never need: an (i) next to a title that shows it on hover or keyboard focus, instead of a
 *  line of grey text read on every visit. The pointer can move onto the note without losing it, Esc closes it, and
 *  near the right edge it opens to the left so it is never cut off. */
let tipSeq = 0;
export function InfoTip({ text, class: cls }: { text: string; class?: string }) {
  const [open, setOpen] = useState(false);
  const [flip, setFlip] = useState(false);
  const [up, setUp] = useState(false);
  const [id] = useState(() => `tip-${++tipSeq}`);
  const bubble = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const el = bubble.current;
    if (!open || !el) return;
    const icon = el.parentElement!.getBoundingClientRect();
    let right = window.innerWidth, bottom = window.innerHeight;
    for (let p = el.parentElement; p; p = p.parentElement) {
      const s = getComputedStyle(p);
      if (s.overflowX !== "visible" || s.overflowY !== "visible") {
        const r = p.getBoundingClientRect();
        right = Math.min(right, r.right); bottom = Math.min(bottom, r.bottom);
        break;
      }
    }
    setFlip(icon.left - 10 + el.offsetWidth > right - 8);
    setUp(icon.bottom + 6 + el.offsetHeight > bottom - 8 && icon.top - 6 - el.offsetHeight > 0);
  }, [open]);
  useLayoutEffect(() => {
    if (!open) return;
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); setOpen(false); }
    };
    document.addEventListener("keydown", esc, true);
    return () => document.removeEventListener("keydown", esc, true);
  }, [open]);
  return (
    <span
      data-infotip-open={open ? "true" : undefined}
      class={cx("relative inline-flex align-[-2px] ml-[6px]", cls)}
      onMouseEnter={() => setOpen(true)}
      onMouseLeave={() => setOpen(false)}
    >
      <button
        type="button"
        aria-label={t("btn.more_info")}
        aria-describedby={id}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        class={cx(
          "inline-flex p-0 border-0 bg-transparent cursor-help rounded-full outline-none focus-visible:shadow-[0_0_0_2px_var(--accent)]",
          open ? "text-text" : "text-text-3",
        )}
      >
        <Icon name="info" size={14} />
      </button>
      <span
        ref={bubble}
        id={id}
        role="tooltip"
        class={cx(
          "absolute z-[60] w-max max-w-[280px] px-[10px] py-2 rounded-sm bg-surface shadow-pop text-text",
          "text-[12px] font-normal leading-[1.5] tracking-normal normal-case whitespace-normal transition-opacity duration-120 ease-ui",
          "before:content-[''] before:absolute before:left-0 before:right-0 before:h-2",
          flip ? "right-[-10px]" : "left-[-10px]",
          up ? "bottom-[calc(100%+6px)] before:bottom-[-8px]" : "top-[calc(100%+6px)] before:top-[-8px]",
          open ? "opacity-100 visible" : "opacity-0 invisible",
        )}
      >
        {text}
      </span>
    </span>
  );
}

export function Field({
  label,
  required,
  tip,
  help,
  as = "label",
  class: cls,
  children,
}: {
  label: ComponentChildren;
  required?: boolean;
  tip?: string;
  help?: ComponentChildren;
  as?: "label" | "div";
  class?: string;
  children: ComponentChildren;
}) {
  const Tag = as;
  return (
    <Tag class={cx("relative flex flex-col gap-[5px] min-w-0", cls)}>
      <span class="text-text-2 text-[12px] font-medium flex items-center">
        {label}
        {required && <i class="text-bad not-italic ml-[3px]">*</i>}
        {tip && as === "div" && <InfoTip text={tip} />}
      </span>
      {children}
      {/* after the input inside <label>: clicking the label focuses the input, not the info icon */}
      {tip && as === "label" && <InfoTip text={tip} class="absolute! top-[1px] right-0 ml-0" />}
      {help && <span class="text-text-2 text-[12px]">{help}</span>}
    </Tag>
  );
}

export function Section({
  title,
  help,
  tip,
  action,
  hideTitle,
  hideHeader,
  class: cls,
  children,
}: {
  title: string;
  help?: string;
  tip?: string;
  action?: ComponentChildren;
  hideTitle?: boolean;
  hideHeader?: boolean;
  class?: string;
  children: ComponentChildren;
}) {
  const showHeader = !hideHeader && (!(hideTitle && !help && !action));
  return (
    <section class={cx("flex flex-col", cls)}>
      {showHeader && (
        <header class="flex justify-between items-end gap-3 mb-[10px]">
          <div>
            {!hideTitle && (
              <div class="flex items-center">
                <h2>{title}</h2>
                {tip && <InfoTip text={tip} />}
              </div>
            )}
            {help && <p class="text-text-2 text-[12.5px] mt-[2px] mb-0">{help}</p>}
          </div>
          {action}
        </header>
      )}
      {children}
    </section>
  );
}

/** A labelled row: label + help on the left, control on the right (or below for wide controls). */
export function Row({
  label,
  help,
  tip,
  children,
  wide,
  class: cls,
}: {
  label: string;
  help?: string;
  tip?: string;
  children: ComponentChildren;
  wide?: boolean;
  class?: string;
}) {
  return (
    <div
      data-review-row={wide ? "wide" : "narrow"}
      class={cx(
        "flex gap-4 py-[11px] border-b border-border first:pt-0 last:border-b-0 last:pb-0",
        wide ? "flex-col items-stretch gap-[6px]" : "items-center justify-between",
        cls,
      )}
    >
      <div class="min-w-0">
        <div class="font-medium">
          {label}
          {tip && <InfoTip text={tip} />}
        </div>
        {help && <div class="text-text-2 text-[12px]">{help}</div>}
      </div>
      <div
        class={cx(
          "flex items-center gap-2",
          wide
            ? "flex-auto [&_[data-ui-input]]:w-full [&_[data-ui-select]]:w-full"
            : "shrink-0 [&_[data-ui-input]]:w-[200px] [&_[data-ui-input][type=number]]:w-[92px] [&_[data-ui-input][type=number]]:text-right [&_[data-ui-select]]:w-[200px]",
        )}
      >
        {children}
      </div>
    </div>
  );
}

export function TextInput(p: {
  value: string | number;
  onInput: (v: string) => void;
  placeholder?: string;
  type?: string;
  mono?: boolean;
  autoFocus?: boolean;
  disabled?: boolean;
  invalid?: boolean;
  "aria-label"?: string;
  maxLength?: number;
  class?: string;
  title?: string;
  list?: string;
  onFocus?: () => void;
  onBlur?: () => void;
  onKeyDown?: (e: KeyboardEvent) => void;
  inputRef?: Ref<HTMLInputElement>;
}) {
  const localRef = useRef<HTMLInputElement>(null);
  useEffect(() => { if (p.autoFocus) localRef.current?.focus(); }, []);
  const setRef = (el: HTMLInputElement | null) => {
    localRef.current = el;
    if (typeof p.inputRef === "function") p.inputRef(el);
    else if (p.inputRef) (p.inputRef as { current: HTMLInputElement | null }).current = el;
  };
  return (
    <input
      ref={setRef}
      data-ui-input=""
      type={p.type ?? "text"}
      value={p.value}
      placeholder={p.placeholder}
      spellcheck={false}
      disabled={p.disabled}
      aria-label={p["aria-label"]}
      maxLength={p.maxLength}
      title={p.title}
      list={p.list}
      onFocus={p.onFocus}
      onBlur={p.onBlur}
      onKeyDown={p.onKeyDown}
      onInput={(e) => p.onInput((e.target as HTMLInputElement).value)}
      class={cx(
        INPUT_CLASS,
        p.mono && "font-mono text-[12px]",
        p.invalid && INPUT_INVALID_CLASS,
        p.class,
      )}
    />
  );
}

export function TextArea(p: {
  value: string;
  onInput: (v: string) => void;
  rows?: number;
  placeholder?: string;
  mono?: boolean;
  readOnly?: boolean;
  maxLength?: number;
  "aria-label"?: string;
  class?: string;
}) {
  return (
    <textarea
      data-ui-input=""
      rows={p.rows ?? 3}
      value={p.value}
      placeholder={p.placeholder}
      readOnly={p.readOnly}
      maxLength={p.maxLength}
      aria-label={p["aria-label"]}
      onInput={(e) => p.onInput((e.currentTarget as HTMLTextAreaElement).value)}
      class={cx(TEXTAREA_CLASS, p.mono && "font-mono text-[12px]", p.class)}
    />
  );
}

/** A secret that is an address (a robot's webhook URL): shown as typed. */
export function isAddress(f: { key: string; placeholder?: string | null }): boolean {
  return /(^|\.)url$/.test(f.key) || /^https?:\/\//.test(f.placeholder ?? "");
}

/** A secret typed by hand: hidden by default, with an eye to check what was typed or pasted. */
export function SecretInput({
  value,
  onInput,
  placeholder,
  address,
}: {
  value: string;
  onInput: (v: string) => void;
  placeholder?: string;
  address?: boolean;
}) {
  const [shown, setShown] = useState(false);
  if (address) return <TextInput mono value={value} placeholder={placeholder} onInput={onInput} />;
  return (
    <div class="relative flex-1 min-w-0">
      <TextInput mono type={shown ? "text" : "password"} value={value} placeholder={placeholder} onInput={onInput} class="pr-[34px]" />
      {value !== "" && (
        <IconButton
          label={t(shown ? "btn.hide" : "btn.show")}
          onClick={() => setShown(!shown)}
          class="absolute! right-[3px] top-1/2 -translate-y-1/2 w-[26px]! h-6!"
        >
          <Icon name={shown ? "eye-off" : "eye"} size={15} />
        </IconButton>
      )}
    </div>
  );
}

/** A repository pattern as the backend accepts it (config.rs is_repo_pattern). */
export function cleanRepo(raw: string, accounts: Account[] = []): string | null {
  let s = raw.trim();
  const url = s.match(/^(?:https?:\/\/([^/\s]+)|([^/\s]+\.[a-z]{2,}(?::\d+)?))\/([^?#\s]+\/[^?#\s]+)/i);
  if (url) {
    const host = (url[1] || url[2]).toLowerCase();
    const path = url[3].replace(/\/+$/, "");
    const pathLower = path.toLowerCase();
    const prefix = accounts.filter((a) => a.kind === "gitlab" && a.enabled)
      .map((a) => a.url.trim().replace(/^https?:\/\//i, "").replace(/\/+$/, "") || "gitlab.com")
      .filter((base) => base.split("/")[0].toLowerCase() === host)
      .map((base) => (base + "/").slice(host.length + 1))
      .filter((mount) => pathLower.startsWith(mount.toLowerCase()))
      .sort((a, b) => b.length - a.length)[0];
    const gitlab = prefix !== undefined || host === "gitlab.com" || path.includes("/-/") || path.includes("/merge_requests/");
    s = gitlab ? path.slice(prefix?.length ?? 0).split(/\/(?:-|merge_requests)\//)[0]
      : path.split("/").slice(0, 2).join("/");
  }
  s = s.replace(/[#!]\d+$/, "").replace(/\.git$/, "");
  if (s === "*") return s;
  const parts = s.split("/");
  const ok = (p: string) => p === "*" || p === "@me" || /^[\p{L}\p{N}_.-]+$/u.test(p);
  return parts.length >= 2 && parts.every((p) => p && ok(p)) ? s : null;
}

/** A login pattern (config.rs is_login_pattern). */
export function cleanLogin(raw: string): string | null {
  let s = raw.trim();
  const url = s.match(/^(?:https?:\/\/)?[^/\s]+\.[a-z]{2,}\/([^/\s?#]+)\/?$/i);
  if (url) s = url[1];
  if (s.toLowerCase() === "@me") return "@me";
  s = s.replace(/^@/, "");
  const core = s.endsWith("[bot]") ? s.slice(0, -5) : s;
  return core && /^[A-Za-z0-9*._-]+$/.test(core) ? s : null;
}

/** A list edited as chips with validation and keyboard suggestions. */
export function TagInput({
  value,
  onChange,
  kind,
  placeholder,
  suggest = [],
}: {
  value: string[];
  onChange: (v: string[]) => void;
  kind: "repo" | "login";
  placeholder?: string;
  suggest?: string[];
}) {
  const [text, setText] = useState("");
  const [err, setErr] = useState("");
  const [focus, setFocus] = useState(false);
  const [hi, setHi] = useState(-1);
  const [shut, setShut] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const { draft } = useStore();
  const clean = kind === "repo" ? (raw: string) => cleanRepo(raw, draft.forges) : cleanLogin;
  const has = (x: string) => value.some((v) => v.toLowerCase() === x.toLowerCase());
  const q = text.trim().toLowerCase();
  const focused = focus || (typeof document !== "undefined" && document.activeElement === input.current);
  const options = focused && !shut ? suggest.filter((x) => !has(x) && (!q || x.toLowerCase().includes(q))).slice(0, 6) : [];

  const add = (raw: string) => {
    const items = raw.split(/[\s,，;；]+/).filter(Boolean);
    const next = [...value];
    const bad: string[] = [];
    for (const it of items) {
      const c = clean(it);
      if (!c) bad.push(it);
      else if (!next.some((v) => v.toLowerCase() === c.toLowerCase())) next.push(c);
    }
    if (next.length !== value.length) onChange(next);
    setErr(bad.length ? t(kind === "repo" ? "tag.bad_repo" : "tag.bad_login", { x: bad.join(" ") }) : "");
    setText(bad.join(" "));
    setHi(-1);
  };
  const remove = (i: number) => { onChange(value.filter((_, j) => j !== i)); input.current?.focus(); };

  const key = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown" && options.length) { e.preventDefault(); setHi((i) => Math.min(i + 1, options.length - 1)); return; }
    if (e.key === "ArrowUp" && options.length) { e.preventDefault(); setHi((i) => Math.max(i - 1, -1)); return; }
    if (e.key === "Escape") { if (options.length) { e.preventDefault(); e.stopPropagation(); } setHi(-1); setShut(true); return; }
    if (e.key === "Enter" || ((e.key === "," || e.key === " " || e.key === "Tab") && text.trim())) {
      if (e.key === "Enter" && hi >= 0 && options[hi]) { e.preventDefault(); add(options[hi]); return; }
      if (!text.trim()) return;
      e.preventDefault();
      add(text);
      return;
    }
    if (e.key === "Backspace" && !text && value.length) { e.preventDefault(); remove(value.length - 1); }
  };

  return (
    <div class="relative min-w-0 flex-auto w-full">
      <div
        onMouseDown={(e) => { if (e.target === e.currentTarget) { e.preventDefault(); input.current?.focus(); } }}
        class={cx(
          "flex flex-wrap items-center gap-1 w-full h-auto min-h-8 px-[5px] py-[3px] rounded-sm border bg-surface text-text shadow-xs cursor-text",
          "transition-[border-color,box-shadow] duration-120 ease-ui focus-within:border-accent focus-within:shadow-[0_0_0_3px_var(--accent-bg)]",
          err ? "border-bad" : "border-border-strong",
        )}
      >
        {value.map((v, i) => (
          <span
            key={v}
            class="inline-flex items-center gap-[2px] h-[22px] pl-[7px] pr-[3px] rounded-[5px] bg-surface-2 border border-border text-text text-[12px] max-w-full"
          >
            <span class="font-mono text-[12px] overflow-hidden text-ellipsis whitespace-nowrap">{v}</span>
            <button
              type="button"
              aria-label={t("btn.remove")}
              onClick={() => remove(i)}
              class="grid place-items-center w-[17px] h-[17px] border-0 rounded-[4px] bg-transparent text-text-3 cursor-pointer p-0 hover:bg-surface-3 hover:text-text"
            >
              <Icon name="x" size={12} />
            </button>
          </span>
        ))}
        <input
          ref={input}
          value={text}
          spellcheck={false}
          placeholder={value.length ? "" : placeholder}
          onInput={(e) => { setText((e.target as HTMLInputElement).value); setErr(""); setHi(-1); setShut(false); }}
          onKeyDown={key}
          onPaste={(e) => { const d = e.clipboardData?.getData("text") ?? ""; if (/[\s,，;；]/.test(d.trim())) { e.preventDefault(); add(text + d); } }}
          onFocus={() => { setFocus(true); setShut(false); }}
          onBlur={() => { setFocus(false); if (text.trim()) add(text); }}
          class="flex-1 min-w-[48px] h-6 border-0 px-[5px] py-0 bg-transparent text-text font-mono text-[12.5px] outline-none placeholder:text-text-3"
        />
      </div>
      {options.length > 0 && (
        <ul data-menu="tags" role="listbox" class={cx(POP_MENU_CLASS, "absolute! left-0 right-0 top-[calc(100%+4px)]")}>
          {options.map((o, i) => (
            <li
              key={o}
              role="option"
              aria-selected={false}
              onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => { e.preventDefault(); add(o); }}
              class={cx("flex items-center justify-between gap-[14px] h-[30px] px-[9px] rounded-[6px] text-[13px] text-text cursor-pointer", i === hi && "bg-surface-2")}
            >
              <span class="font-mono text-[12px] overflow-hidden text-ellipsis whitespace-nowrap block">{o}</span>
            </li>
          ))}
        </ul>
      )}
      {err && <div class="mt-1 text-bad text-[12px]">{err}</div>}
    </div>
  );
}

/** A custom dropdown menu (never native <select>) with full keyboard navigation. */
export function Select({
  value,
  options,
  onChange,
  "aria-label": ariaLabel,
  class: cls,
}: {
  value: string;
  options: [string, string][];
  onChange: (v: string) => void;
  "aria-label"?: string;
  class?: string;
}) {
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(0);
  const [pos, setPos] = useState({ left: 0, top: 0, width: 0 });
  const wrap = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const current = options.findIndex(([v]) => v === value);

  const show = () => {
    const r = btn.current!.getBoundingClientRect();
    const h = Math.min(options.length * 32 + 10, 280);
    const up = r.bottom + 4 + h > window.innerHeight - 8 && r.top - 4 - h > 8;
    setPos({ left: r.left, width: r.width, top: up ? r.top - 4 - h : r.bottom + 4 });
    setHi(Math.max(current, 0));
    setOpen(true);
  };
  const pick = (i: number) => {
    setOpen(false);
    btn.current?.focus();
    if (options[i] && options[i][0] !== value) onChange(options[i][0]);
  };

  useEffect(() => {
    if (!open) return;
    const outside = (e: Event) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    const away = (e: Event) => { if (!(e.target as Element)?.closest?.("[data-menu='select']")) setOpen(false); };
    const resize = () => setOpen(false);
    document.addEventListener("mousedown", outside, true);
    document.addEventListener("scroll", away, true);
    window.addEventListener("resize", resize);
    return () => {
      document.removeEventListener("mousedown", outside, true);
      document.removeEventListener("scroll", away, true);
      window.removeEventListener("resize", resize);
    };
  }, [open]);

  const key = (e: KeyboardEvent) => {
    const last = options.length - 1;
    if (!open) {
      if (["ArrowDown", "ArrowUp", "Enter", " "].includes(e.key)) { e.preventDefault(); show(); }
      return;
    }
    const go: Record<string, () => void> = {
      ArrowDown: () => setHi((i) => Math.min(i + 1, last)),
      ArrowUp: () => setHi((i) => Math.max(i - 1, 0)),
      Home: () => setHi(0),
      End: () => setHi(last),
      Enter: () => pick(hi),
      " ": () => pick(hi),
      Escape: () => { e.stopPropagation(); setOpen(false); },
      Tab: () => setOpen(false),
    };
    if (go[e.key]) { if (e.key !== "Tab") e.preventDefault(); go[e.key](); }
  };

  return (
    <div data-ui-select="" class={cx("relative min-w-0", cls)} ref={wrap}>
      <button
        type="button"
        ref={btn}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={ariaLabel}
        onClick={() => (open ? setOpen(false) : show())}
        onKeyDown={key}
        class={cx(INPUT_CLASS, "flex items-center justify-between gap-2 text-left cursor-pointer group")}
      >
        <span class="overflow-hidden text-ellipsis whitespace-nowrap block">{current >= 0 ? options[current][1] : value}</span>
        <svg
          width="12"
          height="12"
          viewBox="0 0 12 12"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
          class={cx("shrink-0 text-text-3 transition-transform duration-150 ease-ui", open && "rotate-180")}
        >
          <path d="M3 4.5L6 7.5L9 4.5" />
        </svg>
      </button>
      {open && (
        <ul data-menu="select" role="listbox" style={{ left: pos.left, top: pos.top, minWidth: pos.width }} class={POP_MENU_CLASS}>
          {options.map(([v, l], i) => (
            <li
              key={v}
              role="option"
              aria-selected={v === value}
              onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => e.preventDefault()}
              onClick={(e) => {
                e.preventDefault();
                pick(i);
              }}
              class={cx(
                "flex items-center justify-between gap-[14px] h-[30px] px-[9px] rounded-[6px] text-[13px] cursor-pointer",
                i === hi && "bg-surface-2",
                v === value ? "text-accent-fg font-medium" : "text-text",
              )}
            >
              <span class="overflow-hidden text-ellipsis whitespace-nowrap block">{l}</span>
              {v === value && <Icon name="check" size={14} class="shrink-0 text-accent-fg" />}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function Segmented({
  value,
  options,
  onChange,
  fullWidth,
  class: cls,
}: {
  value: string;
  options: [string, string][];
  onChange: (v: string) => void;
  fullWidth?: boolean;
  class?: string;
}) {
  return (
    <div
      role="tablist"
      class={cx(
        "p-[3px] gap-[2px] rounded-[8px] bg-surface-2 border border-border",
        fullWidth ? "flex flex-nowrap w-full overflow-x-auto no-scrollbar" : "inline-flex flex-wrap",
        cls,
      )}
    >
      {options.map(([v, l]) => (
        <button
          key={v}
          type="button"
          role="tab"
          aria-selected={v === value}
          onClick={() => onChange(v)}
          class={cx(
            "border-0 font-sans text-[12px] rounded-[6px] cursor-pointer press-sm whitespace-nowrap",
            fullWidth ? "flex-[1_0_auto] px-[6px] py-1 text-center" : "px-[10px] py-1",
            v === value
              ? "bg-seg-on text-text font-semibold shadow-[0_0_0_1px_var(--border),var(--shadow-xs)]"
              : "bg-transparent text-text-2 font-medium hover:text-text",
          )}
        >
          {l}
        </button>
      ))}
    </div>
  );
}

/** Clean horizontal underline tabs for page-level sections (Settings). */
export function Tabs({
  value,
  options,
  onChange,
}: {
  value: string;
  options: [string, string][];
  onChange: (v: string) => void;
}) {
  return (
    <div class="flex items-center gap-5 border-b border-border -mt-[6px]" role="tablist">
      {options.map(([v, l]) => (
        <button
          key={v}
          type="button"
          role="tab"
          aria-selected={v === value}
          onClick={() => onChange(v)}
          class={cx(
            "relative border-0 bg-transparent px-[2px] pt-2 pb-[10px] font-sans text-[13.5px] cursor-pointer hover:text-text",
            v === value
              ? "text-text font-semibold after:content-[''] after:absolute after:left-0 after:right-0 after:bottom-[-1px] after:h-[2px] after:rounded-t-[2px] after:bg-accent"
              : "text-text-2 font-medium",
          )}
        >
          {l}
        </button>
      ))}
    </div>
  );
}

export function Empty({
  icon = "info",
  children,
  action,
}: {
  icon?: string;
  children: ComponentChildren;
  action?: ComponentChildren;
}) {
  return (
    <div class="grid place-items-center gap-[10px] text-center text-text-3 px-5 py-12">
      <span class="grid place-items-center w-[42px] h-[42px] rounded-lg bg-surface-2 border border-border text-text-3">
        <Icon name={icon} size={20} />
      </span>
      <p class="max-w-[320px] whitespace-pre-line m-0 text-text-2">{children}</p>
      {action}
    </div>
  );
}

const NOTE_TONES = {
  info: "bg-busy-bg border-busy/16 [&>[data-icon]]:text-busy",
  good: "bg-good-bg border-good/18 [&>[data-icon]]:text-good",
  warn: "bg-warn-bg border-warn/20 [&>[data-icon]]:text-warn",
  bad: "bg-bad-bg border-bad/20 [&>[data-icon]]:text-bad",
};

/** An inline message: result of an action, with its tone. */
export function Note({
  tone = "info",
  children,
  class: cls,
}: {
  tone?: "info" | "good" | "warn" | "bad";
  children: ComponentChildren;
  class?: string;
}) {
  const icon = { info: "info", good: "check-circle", warn: "alert", bad: "alert" }[tone];
  return (
    <div
      class={cx(
        "flex gap-[9px] items-start px-3 py-[10px] rounded-sm text-text my-2 border text-pretty",
        "[&>[data-icon]]:mt-[2px] [&>div]:wrap-anywhere [&>div>p:first-child]:mt-0 [&>div>p:first-child]:mb-[6px]",
        NOTE_TONES[tone],
        cls,
      )}
    >
      <Icon name={icon} />
      <div>{children}</div>
    </div>
  );
}

export function Dialog({
  title,
  onClose,
  children,
  footer,
}: {
  title: string;
  onClose: () => void;
  children: ComponentChildren;
  footer?: ComponentChildren;
}) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);
  return createPortal(
    <div
      class="fixed inset-0 bg-[rgba(10,12,18,0.42)] backdrop-blur-[3px] grid grid-rows-[minmax(0,1fr)] place-items-center p-6 animate-fade z-[55]"
      onClick={(e) => { if (e.target === e.currentTarget) onClose(); }}
    >
      <div
        data-dialog=""
        role="dialog"
        aria-label={title}
        class="w-[min(560px,100%)] max-h-full flex flex-col bg-surface rounded-[13px] shadow-pop animate-rise"
      >
        <header class="flex justify-between items-center py-2 pl-4 pr-[10px] border-b border-border">
          <h2>{title}</h2>
          <IconButton icon="x" label={t("btn.close")} onClick={() => onClose()} />
        </header>
        <div class="p-4 overflow-y-auto min-h-0 flex flex-col gap-[10px] gutter-stable">{children}</div>
        {footer && <footer class="px-4 py-3 border-t border-border flex justify-end gap-2">{footer}</footer>}
      </div>
    </div>,
    document.body,
  );
}

export const errText = (e: unknown) => t("err.prefix") + String(e);

export type Child = JSX.Element | string | null | false | undefined;
