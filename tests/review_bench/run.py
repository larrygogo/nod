"""Replay pinned local Git snapshots through Nod. See README.md for costs and scoring."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from score import SUITES, report

ROOT = Path(__file__).resolve().parents[2]


def git(*args, cwd=ROOT):
    return subprocess.check_output(["git", *args], cwd=cwd, encoding="utf-8").rstrip("\n")


def build_driver():
    output = subprocess.check_output(
        ["cargo", "build", "--locked", "--features", "review-bench", "--message-format=json"],
        cwd=ROOT / "src-tauri", encoding="utf-8",
    )
    for line in output.splitlines():
        msg = json.loads(line)
        if msg.get("executable") and msg["target"]["name"] == "nod":
            return msg["executable"]
    raise RuntimeError("Nod benchmark binary missing")


def prepare(directory, case, cases):
    remote = directory / "source.git"
    if not remote.exists():
        git("init", "--quiet", "--bare", "-b", "main", str(remote))
        objects = Path(git("rev-parse", "--path-format=absolute", "--git-path", "objects"))
        (remote / "objects/info/alternates").write_bytes((objects.as_posix() + "\n").encode())
    number, base, head = case["number"], case["base"], case["head"]
    git("update-ref", "refs/heads/main", base, cwd=remote)
    git("update-ref", f"refs/pull/{number}/head", head, cwd=remote)
    # Reuse the initial PR description after fixes. Only the snapshot reaches the reviewer.
    initial = cases[case["previous"]] if "previous" in case else case
    first = initial["head"]
    title = initial.get("title") or git("show", "-s", "--format=%s", first)
    body = initial.get("body") or git("show", "-s", "--format=%b", first).split("Co-Authored-By:")[0]
    payload = dict(number=number, head=head, title=title, body=body.strip(),
                   remote=remote.as_posix(), diff=git("diff", "--no-ext-diff", base, head) + "\n")
    (directory / "input.json").write_text(json.dumps(payload), encoding="utf-8")


def measure(driver, directory, debug=False):
    import psutil

    result = directory / "result.json"
    result.unlink(missing_ok=True)
    command = [driver, "--review-bench"]
    env = dict(os.environ, NOD_BENCH_DIR=str(directory), NOD_BENCH_DEBUG="1" if debug else "0")
    log = directory / "autoreview.log"
    if debug:
        log.unlink(missing_ok=True)
    peak = 0
    with subprocess.Popen(command, env=env, cwd=ROOT / "src-tauri") as process:
        parent = psutil.Process(process.pid)
        while process.poll() is None:
            try:
                processes = [parent, *parent.children(recursive=True)]
            except psutil.NoSuchProcess:
                break
            sample = 0
            for proc in processes:
                try:
                    mem = proc.memory_info()
                    sample += getattr(mem, "private", mem.rss)
                except (psutil.NoSuchProcess, psutil.AccessDenied):
                    pass
            peak = max(peak, sample)
            time.sleep(0.08)
    if process.returncode or not result.exists():
        raise RuntimeError("Review driver failed")
    record = json.loads(result.read_text(encoding="utf-8"))
    if debug:
        events = []
        for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
            _, marker, payload = line.partition(" DEBUG ")
            if marker and payload.startswith("{"):
                event = json.loads(payload)
                if event.get("head") == record["head"]:
                    events.append(event)
        record["debug"] = events
    record["peak_mib"] = round(peak / 2**20, 2) if peak else None
    for finding in record["findings"]:
        finding["labels"] = []
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true", help="Include structured review diagnostics in each live result")
    parser.add_argument("--suite", choices=SUITES, default="dev")
    parser.add_argument("--pr", type=int, action="append")
    parser.add_argument("--live", type=Path, metavar="NEW_JSON",
                        help="Use the configured API model and save observations")
    args = parser.parse_args()
    cases = SUITES[args.suite]
    if set(args.pr or []) - {c["number"] for c in cases.values()}:
        parser.error("PR outside the selected suite")
    selected = {k: c for k, c in cases.items() if not args.pr or c["number"] in args.pr}
    for name, case in selected.items():
        if git("merge-base", case["base"], case["head"]) != case["base"]:
            raise ValueError(f"Bad base for {name}")
    print(f"Verified {len(selected)} {args.suite} snapshots", flush=True)
    if not args.live:
        return
    if args.live.exists():
        parser.error("Choose a new output file")
    driver = build_driver()
    run = {"suite": args.suite, "memory": "private" if os.name == "nt" else "rss",
           "selected": list(selected), "results": {}}
    # Freeze the denominator even if the first driver process exits without a result.
    with args.live.open("x", encoding="utf-8") as output:
        json.dump(run, output, indent=2)
    with tempfile.TemporaryDirectory(prefix="nod-review-") as temp:
        for name, case in selected.items():
            prior = case.get("previous")
            if prior and run["results"][prior]["status"] != "dry-run":
                continue
            directory = Path(temp) / str(case["number"])
            directory.mkdir(exist_ok=True)
            prepare(directory, case, cases)
            print(f"Reviewing {name}", flush=True)
            run["results"][name] = measure(driver, directory, args.debug)
            args.live.write_text(json.dumps(run, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(report(run))


if __name__ == "__main__":
    main()
