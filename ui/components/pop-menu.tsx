// Action popover menu rendered in a portal so overflow-clipped panes never truncate it.
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { createPortal } from "preact/compat";
import { Icon } from "../icons";
import { t } from "../i18n";
import { POP_MENU_CLASS, cx } from "../ui";

export type MenuItem = { label: string; icon: string; danger?: boolean; onClick: () => void } | "-";

export function MoreMenu({ items }: { items: MenuItem[] }) {
  return (
    <PopMenu
      items={items}
      label={t("btn.more")}
      trigger={<Icon name="more" />}
      triggerClass="inline-flex items-center justify-center w-[30px] h-7 rounded-sm border border-transparent bg-transparent text-text-2 cursor-pointer hover:bg-surface-2 hover:text-text press-sm"
    />
  );
}

export function PopMenu({
  items,
  label,
  trigger,
  triggerClass,
  left,
}: {
  items: MenuItem[];
  label: string;
  trigger: ComponentChildren;
  triggerClass: string;
  left?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState({ left: -9999, top: -9999 });
  const wrap = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLUListElement>(null);

  useLayoutEffect(() => {
    if (!open) { setPos({ left: -9999, top: -9999 }); return; }
    if (!btn.current || !menu.current) return;
    const r = btn.current.getBoundingClientRect();
    const m = menu.current.getBoundingClientRect();
    const pad = 8;
    const wantLeft = left ? r.left : r.right - m.width;
    const x = Math.max(pad, Math.min(wantLeft, window.innerWidth - m.width - pad));
    const below = r.bottom + 4;
    const above = r.top - 4 - m.height;
    const y = below + m.height > window.innerHeight - pad && above >= pad
      ? above
      : Math.max(pad, Math.min(below, window.innerHeight - m.height - pad));
    setPos({ left: x, top: y });
  }, [open, left]);

  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => {
      const target = e.target as Node;
      if (!wrap.current?.contains(target) && !menu.current?.contains(target)) setOpen(false);
    };
    const onScroll = (e: Event) => {
      if (!menu.current?.contains(e.target as Node)) setOpen(false);
    };
    const onResize = () => setOpen(false);
    document.addEventListener("mousedown", away, true);
    document.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onResize);
    menu.current?.querySelector<HTMLElement>("button")?.focus({ preventScroll: true });
    return () => {
      document.removeEventListener("mousedown", away, true);
      document.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
    };
  }, [open]);

  if (items.length === 0) return null;
  const close = () => { setOpen(false); btn.current?.focus(); };
  const onMenuKey = (e: KeyboardEvent) => {
    const all = [...(menu.current?.querySelectorAll<HTMLElement>("button") ?? [])];
    const i = all.indexOf(document.activeElement as HTMLElement);
    if (e.key === "Escape") { e.preventDefault(); close(); }
    else if (e.key === "ArrowDown") { e.preventDefault(); all[(i + 1) % all.length]?.focus(); }
    else if (e.key === "ArrowUp") { e.preventDefault(); all[(i - 1 + all.length) % all.length]?.focus(); }
    else if (e.key === "Home") { e.preventDefault(); all[0]?.focus(); }
    else if (e.key === "End") { e.preventDefault(); all[all.length - 1]?.focus(); }
    else if (e.key === "Tab") setOpen(false);
  };

  return (
    <div class="relative min-w-0 max-w-full" ref={wrap}>
      <button
        type="button"
        ref={btn}
        class={triggerClass}
        aria-label={label}
        title={label}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        onKeyDown={(e) => {
          if (e.key === "Escape" && open) { e.preventDefault(); setOpen(false); }
          if (e.key === "ArrowDown" && !open) { e.preventDefault(); setOpen(true); }
        }}
      >
        {trigger}
      </button>
      {open && createPortal(
        <ul
          ref={menu}
          data-menu="more"
          role="menu"
          style={{ left: pos.left, top: pos.top }}
          onKeyDown={onMenuKey}
          class={cx(POP_MENU_CLASS, left ? "min-w-[200px]" : "min-w-[164px]")}
        >
          {items.map((it, i) => it === "-" ? (
            <li key={i} role="separator" class="h-px p-0 mx-[6px] my-1 bg-border pointer-events-none" />
          ) : (
            <li key={i} role="none" class="p-0 whitespace-nowrap">
              <button
                type="button"
                role="menuitem"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => { close(); it.onClick(); }}
                class={cx(
                  "flex items-center justify-start gap-2 w-full h-[30px] px-[9px] border-0 rounded-[6px] bg-transparent font-sans text-[13px] text-left cursor-pointer whitespace-nowrap hover:bg-surface-2 focus-visible:bg-surface-2 focus-visible:outline-none",
                  it.danger ? "text-bad [&_[data-icon]]:text-bad" : "text-text [&_[data-icon]]:text-text-3",
                )}
              >
                <Icon name={it.icon} size={14} />
                <span>{it.label}</span>
              </button>
            </li>
          ))}
        </ul>,
        document.body,
      )}
    </div>
  );
}
