// Self-test / health check result list shared by Plugins and Setup.
import { api, type Check } from "../api";
import { Icon } from "../icons";
import { t } from "../i18n";
import { Button, cx } from "../ui";

export function Checks({ checks }: { checks: Check[] }) {
  return (
    <ul class="list-none p-0 m-0 flex flex-col tabular-nums">
      {checks.map((c, i) => {
        const markTone = !c.ok ? "bg-bad-bg text-bad" : c.warn ? "bg-warn-bg text-warn" : "bg-good-bg text-good";
        return (
          <li
            key={`${c.name}-${i}`}
            class="flex gap-[10px] items-start py-2 border-b border-border first:pt-[2px] last:border-b-0 last:pb-[2px]"
          >
            <span class={cx("w-[18px] h-[18px] rounded-full grid place-items-center shrink-0 mt-[1px]", markTone)}>
              <Icon name={c.ok ? (c.warn ? "alert" : "check") : "x"} size={12} />
            </span>
            <div class="flex-1 min-w-0">
              <div>
                <b>{c.name}</b> <span class="text-text-2 wrap-anywhere">{c.detail}</span>
              </div>
              {c.fix && <div class="text-text-2 text-[12px] wrap-anywhere">{c.fix}</div>}
            </div>
            {c.action && c.action !== "plugins" && (
              <Button small onClick={() => api.fix(c.action!)}>{t("btn.fix")}</Button>
            )}
          </li>
        );
      })}
    </ul>
  );
}
