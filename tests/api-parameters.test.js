import { test, expect } from "bun:test";

Object.defineProperty(navigator, "language", { value: "zh-CN", configurable: true });
const { ApiParameters } = await import("../ui/pages/api-parameters");

function form(protocol, models, raw = "") {
  function fields() {
    const view = ApiParameters({
      protocol, models, raw, base: "https://localai.xbot.io/v1",
      onChange: value => { raw = value; },
    });
    const rows = view.props.children[0].props.children;
    return Array.isArray(rows) ? rows : [];
  }
  return {
    field: key => fields().find(row => row.key === key)?.props.children[1].props,
    keys: () => fields().map(row => row.key),
    read: () => JSON.parse(raw || "{}"),
  };
}

for (const [protocol, id, path] of [
  ["openai", "DeepSeek-V4.1-Flash-1214", "thinking.type"],
  ["openai", "deepseek/deepseek-chat", "thinking.type"],
  ["openai", "moonshotai/Kimi-K2.5", "thinking.type"],
  ["openai", "qwen/qwen3-32b", "enable_thinking"],
  ["openai", "xai/grok-3-mini", "reasoning_effort"],
  ["openai", "google/gemini-3-pro", "reasoning_effort"],
  ["openai", "claude-sonnet-4-6", "reasoning_effort"],
  ["openai", "openai/gpt-5.3-codex", "reasoning_effort"],
  ["openai-responses", "o3", "reasoning.effort"],
  ["anthropic", "claude-opus-4-6", "output_config.effort"],
  ["google", "models/gemini-3-pro", "thinkingConfig.thinkingLevel"],
  ["google", "gemini-2.5-flash", "thinkingConfig.thinkingBudget"],
  ["openai", "unknown", "temperature"],
  ["openai", "unknown", "top_p"],
  ["openai", "unknown", "max_tokens"],
  ["openai", "gpt-5", "max_completion_tokens"],
  ["openai-responses", "gpt-5", "max_output_tokens"],
]) {
  test([protocol, id, path].join(" "), () => {
    const initial = { custom: [1, false] };
    const settings = form(protocol, [id], JSON.stringify(initial));
    for (const [value] of settings.field(path).options.slice(1)) {
      settings.field(path).onChange(value);
      expect(path.split(".").reduce((obj, key) => obj[key], settings.read())).toEqual(JSON.parse(value));
      expect(settings.field(path).value).toBe(value);
      settings.field(path).onChange("");
      expect(settings.read()).toEqual(initial);
    }
  });
}

for (const raw of ["{", "null", "[]", "42"]) {
  test("Invalid params " + raw, () => expect(form("openai", ["o3"], raw).keys()).toEqual([]));
}

test("Mixed pool hides incompatible thinking modes", () => {
  expect(form("openai", ["gpt-5", "deepseek-chat"]).keys()).toEqual(["temperature", "top_p", "max_tokens"]);
});
test("Two DeepSeek aliases share a toggle", () => {
  expect(form("openai", ["deepseek-chat", "ds/DeepSeek-V4.1-Flash"]).keys()).toContain("thinking.type");
});
test("Existing custom nested values survive reset", () => {
  const settings = form("openai-responses", ["o3"], '{"reasoning":{"summary":"auto","effort":"xhigh"}}');
  expect(settings.field("reasoning.effort").value).toBe('"xhigh"');
  settings.field("reasoning.effort").onChange("");
  expect(settings.read()).toEqual({ reasoning: { summary: "auto" } });
});
