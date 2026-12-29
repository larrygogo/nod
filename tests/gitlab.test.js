import { test, expect } from "bun:test";

Object.defineProperty(navigator, "language", { value: "zh-CN", configurable: true });
const { recognizePr } = await import("../ui/pages/reviews");
const { cleanRepo, cleanLogin } = await import("../ui/ui");

const accounts = [
  { kind: "gitlab", enabled: true, url: "https://code.example:8443" },
  { kind: "gitlab", enabled: true, url: "https://code.example:8443/gitlab/" },
];

test("MR links and shorthand preview the key used by the worker", () => {
  for (const s of [
    "请看 https://gitlab.com/g/sub/p/-/merge_requests/9/diffs#note_1 谢谢",
    "code.example:8443/gitlab/g/sub/p/-/merge_requests/9?tab=1",
    "https://code.example:8443/g/sub/p/merge_requests/9",
    "g/sub/p !9",
  ]) expect(recognizePr(s, accounts)).toBe("g/sub/p#9");
  expect(recognizePr("https://gitlab.com/o/-/merge_requests/42")).toBeNull();
  expect(recognizePr("https://gitlab.com/o/p/-/issues/42")).toBeNull();
  expect(recognizePr("https://github.com/o/p/pull/5/files")).toBe("o/p#5");
  expect(recognizePr("https://gitee.com/o/p/pulls/5")).toBe("o/p#5");
});

test("scope and approval rules preserve subgroups and GitLab logins", () => {
  expect(cleanRepo("https://gitlab.com/g/sub/p.git")).toBe("g/sub/p");
  expect(cleanRepo("https://code.example:8443/gitlab/g/sub/p/-/merge_requests/5", accounts)).toBe("g/sub/p");
  expect(cleanRepo("https://code.example:8443/GitLab/g/sub/p/-/merge_requests/5", accounts)).toBe("g/sub/p");
  expect(cleanRepo("https://code.example:8443/gitlab2/sub/p", accounts)).toBe("gitlab2/sub/p");
  expect(cleanRepo("g/sub/p!42")).toBe("g/sub/p");
  expect(cleanRepo("https://github.com/o/r/pull/45")).toBe("o/r");
  expect(cleanLogin("@first.last_dev")).toBe("first.last_dev");
});
