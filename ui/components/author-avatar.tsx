// Cached PR author avatar fetched through the Rust backend (so CSP stays `img-src 'self' data:`).
import { useEffect, useState } from "preact/hooks";
import { api } from "../api";
import { cx } from "../ui";

const MAX_CONCURRENT = 4;
const MISS_TTL_MS = 60_000;

const hits = new Map<string, string>();
const misses = new Map<string, number>();
const inflight = new Map<string, Promise<string | null>>();
const queue: (() => void)[] = [];
let active = 0;

function drain() {
  while (active < MAX_CONCURRENT && queue.length > 0) {
    const run = queue.shift()!;
    active++;
    run();
  }
}

function loadAvatar(account: string, author: string): Promise<string | null> {
  const key = `${account}\0${author.toLowerCase()}`;
  const hit = hits.get(key);
  if (hit) return Promise.resolve(hit);
  const missUntil = misses.get(key);
  if (missUntil && missUntil > Date.now()) return Promise.resolve(null);
  const existing = inflight.get(key);
  if (existing) return existing;

  const task = new Promise<string | null>((resolve) => {
    queue.push(() => {
      api.authorAvatar(account, author)
        .then((url) => {
          if (url && url.startsWith("data:image/")) {
            hits.set(key, url);
            misses.delete(key);
            resolve(url);
          } else {
            misses.set(key, Date.now() + MISS_TTL_MS);
            resolve(null);
          }
        })
        .catch(() => {
          misses.set(key, Date.now() + MISS_TTL_MS);
          resolve(null);
        })
        .finally(() => {
          inflight.delete(key);
          active--;
          drain();
        });
    });
    drain();
  });
  inflight.set(key, task);
  return task;
}

export function AuthorAvatar({ account, author, size = 16, inline = false, class: cls }: {
  account: string; author: string; size?: number; inline?: boolean; class?: string;
}) {
  const key = account && author ? `${account}\0${author.toLowerCase()}` : "";
  const [src, setSrc] = useState<string | null>(() => (key ? hits.get(key) ?? null : null));

  useEffect(() => {
    if (!key) { setSrc(null); return; }
    const hit = hits.get(key);
    if (hit) { setSrc(hit); return; }
    setSrc(null);
    let alive = true;
    loadAvatar(account, author).then((url) => { if (alive) setSrc(url); });
    return () => { alive = false; };
  }, [account, author, key]);

  if (!src) return null;
  return (
    <img
      src={src}
      alt=""
      width={size}
      height={size}
      style={{ width: size, height: size }}
      onError={() => setSrc(null)}
      class={cx(
        "rounded-full object-cover shrink-0 inset-ring",
        inline && "inline-block align-[-2.5px] mr-1",
        cls,
      )}
    />
  );
}
