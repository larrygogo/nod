// Selectable option card shared by Setup and AddAccount.
import type { ComponentChildren } from "preact";
import { Icon, Tile } from "../icons";
import { cx } from "../ui";

export function ChoiceCard({
  icon,
  title,
  description,
  badges,
  selected,
  multi,
  onPick,
  children,
}: {
  icon: string;
  title: string;
  description?: string;
  badges?: ComponentChildren;
  selected: boolean;
  multi?: boolean;
  onPick: () => void;
  children?: ComponentChildren;
}) {
  const button = (
    <button
      type="button"
      onClick={onPick}
      aria-pressed={selected}
      class={cx(
        "flex gap-3 items-center w-full px-[14px] py-[11px] rounded-md text-inherit font-sans text-left cursor-pointer press-row",
        children !== undefined
          ? "border-0 shadow-none bg-transparent"
          : cx(
              "border bg-surface",
              selected ? "border-accent shadow-[0_0_0_3px_var(--accent-bg)]" : "border-border hover:border-border-strong",
            ),
      )}
    >
      <Tile icon={icon} size={28} />
      <span class="flex-1 min-w-0 flex flex-col gap-[2px]">
        <span class="font-semibold flex items-center gap-[6px] flex-wrap">
          {title}
          {badges}
        </span>
        {description && <span class="text-text-2 text-[12px]">{description}</span>}
      </span>
      <span
        class={cx(
          "w-[18px] h-[18px] grid place-items-center shrink-0 border-[1.5px] text-accent-text",
          multi ? "rounded-[5px]" : "rounded-full",
          selected ? "bg-accent border-accent" : "border-border-strong",
        )}
      >
        {selected && <Icon name="check" size={12} />}
      </span>
    </button>
  );

  if (children === undefined) return button;

  return (
    <div
      class={cx(
        "rounded-md border bg-surface shadow-card transition-[border-color,box-shadow] duration-120 ease-ui",
        selected ? "border-accent shadow-[0_0_0_3px_var(--accent-bg)]" : "border-border hover:border-border-strong",
      )}
    >
      {button}
      {selected && children && (
        <div class="pl-14 max-[760px]:pl-4 pr-4 pt-1 pb-4 animate-fade">{children}</div>
      )}
    </div>
  );
}
