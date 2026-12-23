import { expect, test } from "bun:test";
import { allowNativeKey, nativeGeminiBase, nativeKeySelected } from "../ui/gemini-native";

test("native relay suggestion changes only a final v1 path on HTTPS", () => {
  expect(nativeGeminiBase("https://relay.example:9443/team/v1/")).toBe("https://relay.example:9443/team/v1beta");
  for (const url of [
    "https://relay.example/team/v1beta", "https://relay.example/v1/models",
    "https://relay.example/?key=/v1", "https://relay.example/#/v1", "https://id@relay.example/v1",
    "http://relay.example/v1", "https://api.openai.com/v1", "/v1",
  ]) expect(nativeGeminiBase(url)).toBeUndefined();
});

test("key reuse requires the explicit native action on this exact engine and path", () => {
  const key = "review.apis.api6.key";
  const from = "https://relay.example/v1";
  const to = nativeGeminiBase(from);
  const cfg = { review: { apis: [{ id: "api6", protocol: "google" }] } };
  expect(nativeKeySelected(cfg, key, from, to)).toBe(false);
  allowNativeKey(cfg, key, true);
  expect(nativeKeySelected(cfg, key, from, to)).toBe(true);
  expect(nativeKeySelected(cfg, key, from, "https://other.example/v1beta")).toBe(false);
  expect(nativeKeySelected(cfg, "review.api.key", from, to)).toBe(false);
  cfg.review.apis[0].protocol = "openai";
  expect(nativeKeySelected(cfg, key, from, to)).toBe(false);
  allowNativeKey(cfg, key, false);
  expect(cfg._geminiNative).toBeUndefined();
});
