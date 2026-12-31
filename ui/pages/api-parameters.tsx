import type { ComponentChildren } from "preact";
import { lang } from "../i18n";
import { Select } from "../ui";

type Params = Record<string, unknown>;
function object(value: unknown): value is Params {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function parse(raw: string) {
  try {
    const value = JSON.parse(raw.trim() || "{}");
    return object(value) ? value : null;
  } catch {
    return null;
  }
}

export function ApiParameters({ protocol, base, models, raw, onChange, children }: {
  protocol: string; base: string; models: string[]; raw: string;
  onChange: (raw: string) => void; children: ComponentChildren;
}) {
  const en = lang() === "en";
  const parsed = parse(raw);
  const params = parsed ?? {};

  const ids = models.map(id => id.trim().toLowerCase().split("/").pop() ?? "");
  const all = (pattern: RegExp) => ids.length > 0 && ids.every(id => pattern.test(id));
  const chat = protocol === "openai";
  const responses = protocol === "openai-responses";
  const reasoning = (chat || responses) && all(/^(gpt-5(?!.*(chat|pro))|o[134](-|$)|codex(-|$))/);
  const kimi = all(/^kimi-k2\.5(?:-|$)/);
  const gemini3 = all(/^gemini-3[.-]/);
  const claude = all(/^claude-(?:opus-4[.-][56]|sonnet-4[.-]6)/);
  const relay = chat && !/^https:\/\/api\.openai\.com(\/|$)/i.test(base.trim());
  const fields: ComponentChildren[] = [];
  const managed = new Set<string>();
  function choice(label: string, path: string, values: unknown[], labels: string[] = []) {
    const [key, sub] = path.split(".");
    const parent = params[key];
    if (sub && parent !== undefined && !object(parent)) return;
    managed.add(key);
    const current = sub && object(parent) ? parent[sub] : parent;
    const options: [string, string][] = [["", en ? "Default" : "默认"]];
    values.forEach((v, i) => options.push([JSON.stringify(v), labels[i] ?? String(v)]));
    const selected = JSON.stringify(current) ?? "";
    if (!options.some(([v]) => v === selected)) options.push([selected, (en ? "Custom " : "自定义 ") + selected]);
    fields.push(<div class="relative flex flex-col gap-[5px] min-w-0" key={path}>
      <span class="text-text-2 text-[12px] font-medium">{label}</span>
      <Select value={selected} options={options} onChange={v => {
        const next = { ...params };
        const target: Params = sub ? { ...(object(parent) ? parent : {}) } : next;
        if (v) target[sub || key] = JSON.parse(v);
        else delete target[sub || key];
        if (sub) {
          if (Object.keys(target).length) next[key] = target;
          else delete next[key];
        }
        onChange(Object.keys(next).length ? JSON.stringify(next) : "");
      }} />
    </div>);
  }

  const thinking = en ? "Thinking" : "深度思考";
  const toggle = en ? ["On", "Off"] : ["开启", "关闭"];
  const effort = en ? "Reasoning effort" : "推理强度";
  const levels = en ? ["Low", "Medium", "High"] : ["低", "中", "高"];
  if (chat && all(/^grok-3-mini(-|$)/)) {
    choice(effort, "reasoning_effort", ["low", "high"], [levels[0], levels[2]]);
  } else if (chat && gemini3) {
    choice(effort, "reasoning_effort", ["low", "high"], [levels[0], levels[2]]);
  } else if (protocol === "anthropic" && claude) {
    choice(effort, "output_config.effort", ["low", "medium", "high"], levels);
  } else if (reasoning || (relay && all(/^(claude-|gemini-2\.5-)/))) {
    choice(effort, responses ? "reasoning.effort" : "reasoning_effort", ["low", "medium", "high"], levels);
  } else if (chat && (kimi || all(/^deepseek-(?:chat|reasoner|v4(?:\.\d+)*)(?:-|$)/))) {
    choice(thinking, "thinking.type", ["enabled", "disabled"], toggle);
  } else if (chat && all(/^qwen3-(8b|14b|32b|30b-a3b|235b-a22b)$/)) {
    choice(thinking, "enable_thinking", [true, false], toggle);
  } else if (protocol === "google" && gemini3) {
    choice(effort, "thinkingConfig.thinkingLevel", ["LOW", "HIGH"], [levels[0], levels[2]]);
  } else if (protocol === "google" && all(/^(models\/)?gemini-2\.5-flash/)) {
    choice(thinking, "thinkingConfig.thinkingBudget", [-1, 0, 1024, 4096], [en ? "Dynamic" : "动态", toggle[1]]);
  }

  const showRelayHint = relay && fields.length > 0;
  if (!reasoning && !params.thinking && !kimi) {
    choice(en ? "Temperature" : "温度", "temperature", [null, 0, 0.2, 0.5, 0.7, 1], [en ? "Provider default" : "供应商默认"]);
    if (protocol !== "anthropic") choice("Top P", "top_p", [0.5, 0.8, 0.9, 0.95, 1]);
  }
  const limit = "max_completion_tokens" in params ? "max_completion_tokens"
    : "max_tokens" in params ? "max_tokens" : responses ? "max_output_tokens"
    : chat && all(/^(openai\/)?(gpt-|o[134])/) ? "max_completion_tokens" : "max_tokens";
  choice(en ? "Max output tokens" : "输出上限（Token）", limit, [1024, 2048, 4096, 8192, 16384, 32768]);
  const extra = Object.keys(params).filter(k => !managed.has(k));
  return <>
    <div class="grid grid-cols-[repeat(auto-fit,minmax(160px,1fr))] gap-3">
      {parsed ? fields : <span class="text-text-2 text-[12px]">{en ? "Enter a valid JSON object to use presets." : "请先将参数修正为有效的 JSON 对象，再使用快捷设置。"}</span>}
    </div>
    {showRelayHint && <span class="text-text-2 text-[12px]">{en ? "Check that your endpoint supports this reasoning parameter" : "请确认接口支持此推理参数"} · {String([...managed][0])}</span>}
    <details>
      <summary class="text-text-2 text-[12px] cursor-pointer">{en ? "Advanced JSON" : "高级参数 JSON"}
        {extra.length > 0 && " · " + extra.join(", ")}</summary>
      {children}
    </details>
  </>;
}
