import type { Config } from "./api";

// Use the address the user configured. Never follow a URL from an error.
// The desktop side rechecks the same literal version change before key reuse.
export function nativeGeminiBase(base: string): string | undefined {
  const from = base.replace(/\/+$/, "");
  if (!from.endsWith("/v1") || /[\\?#\s]/.test(from)) return;
  try {
    const parsed = new URL(from);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password ||
        !parsed.pathname.endsWith("/v1") || ["api.openai.com", "api.anthropic.com"].includes(parsed.hostname)) return;
    return from + "beta";
  } catch {
    return;
  }
}

// The marker is a window-only list of secret field names, never key values.
// Editing a destination manually cancels the shortcut for that engine.
export function allowNativeKey(cfg: Config, name: string, allow: boolean) {
  const names = new Set(cfg._geminiNative ?? []);
  if (allow) names.add(name);
  else names.delete(name);
  if (names.size) cfg._geminiNative = [...names];
  else delete cfg._geminiNative;
}

export function nativeKeySelected(cfg: Config, name: string, before: string, after: string) {
  if (!cfg._geminiNative?.includes(name) || !after || nativeGeminiBase(before) !== after) return false;
  const endpoint = name === "review.api.key" ? cfg.review.api :
    cfg.review.apis?.find((a: { id: string }) => name === `review.apis.${a.id}.key`);
  return endpoint?.protocol === "google";
}
