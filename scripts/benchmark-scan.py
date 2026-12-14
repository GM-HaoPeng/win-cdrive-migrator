"""Read-only scan comparisons on fresh generated fixtures; no automatic cleanup."""
import argparse
import json
import statistics
import subprocess
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ROOT = REPO / "artifacts/scan-performance"

def prepare():
    for layout, apps, directories, files in [("many", 8, 20, 100), ("single", 1, 80, 200)]:
        base = ROOT / layout
        base.mkdir(exist_ok=False)
        for app in range(apps):
            for directory in range(directories):
                folder = base / f"应用-{app:02}" / f"目录-{directory:03}"
                folder.mkdir(parents=True)
                for file in range(files):
                    (folder / f"文件-{file:03}.dat").write_bytes(bytes([file % 251]) * (file + 1))
        protected = base / ".ssh"
        protected.mkdir()
        (protected / "sentinel.txt").write_text("synthetic protected fixture", encoding="utf-8")
    print("Prepared 32000 files in two layouts; fixtures retained.", flush=True)

def run(exe, layout, workers=None):
    command = [str(exe), "scan", "--sandbox", str(ROOT / layout), "--min-mib", "0"]
    if workers is not None:
        command += ["--scan-workers", str(workers)]
    start = time.perf_counter()
    result = subprocess.run(command, capture_output=True, check=True, encoding="utf-8")
    elapsed = time.perf_counter() - start
    records = sorted([json.loads(line) for line in result.stdout.splitlines() if line], key=lambda r: r["source"])
    return elapsed, records

def measure(after=None):
    before = ROOT / "cdrive-cli-before.exe"
    report = {"scope": "warm/repeated filesystem metadata scan, includes CLI startup; no cold-cache claim", "layouts": {}}
    for layout in ["many", "single"]:
        variants = {"before": (before, None)}
        if after:
            variants.update({"after_1": (after, 1), "after_2": (after, 2), "after_4": (after, 4)})
        samples = {key: [] for key in variants}
        expected = None
        for repetition in range(4):
            keys = list(variants)
            if repetition % 2:
                keys.reverse()
            for key in keys:
                exe, workers = variants[key]
                elapsed, records = run(exe, layout, workers)
                if expected is None:
                    expected = records
                assert records == expected, f"statistics changed: {layout}/{key}"
                if repetition:
                    samples[key].append(round(elapsed, 6))
                print(f"{layout}/{key}/{repetition}: {elapsed:.4f}s", flush=True)
        report["layouts"][layout] = {key: {"samples_seconds": values, "median_seconds": statistics.median(values)} for key, values in samples.items()}
        report["layouts"][layout]["result_identical"] = True
        report["layouts"][layout]["candidate_count"] = len(expected)
    path = ROOT / ("comparison.json" if after else "baseline.json")
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(path, flush=True)

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--prepare", action="store_true")
    parser.add_argument("--after", type=Path)
    args = parser.parse_args()
    if args.prepare:
        prepare()
    measure(args.after.resolve() if args.after else None)
