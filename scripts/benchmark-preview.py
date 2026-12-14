"""Read-only, alternating warm-cache preview comparisons on a retained test fixture."""
import argparse
import json
import statistics
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "artifacts/preview-performance"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--before", type=Path, default=OUT / "preview-before.exe")
    parser.add_argument("--after", type=Path, default=ROOT / "target/release/examples/preview_timing.exe")
    args = parser.parse_args()
    source = json.loads((OUT / "fixture.json").read_text(encoding="utf-8"))["source"]
    samples = {"before": [], "after": []}
    expected = None
    for run in range(4):
        for key in (["before", "after"] if run % 2 == 0 else ["after", "before"]):
            process = subprocess.run([str(getattr(args, key)), source], capture_output=True, check=True, encoding="utf-8")
            record = json.loads(process.stdout)
            elapsed = record.pop("elapsed_ms")
            assert record["source_exists"] and not record["destination_exists"]
            if expected is None:
                expected = record
            assert record == expected, "preview paths or statistics changed"
            samples[key].append(elapsed)
    medians = {key: statistics.median(values) for key, values in samples.items()}
    report = {"scope": "same 2000-file fixture, repeated/warm-cache preview; full execution verification retained before any rename/copy", "statistics_and_paths": expected, "samples_ms": samples, "median_ms": medians, "ratio": medians["before"] / medians["after"]}
    (OUT / "comparison.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=True))


if __name__ == "__main__":
    main()
