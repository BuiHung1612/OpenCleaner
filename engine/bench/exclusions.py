#!/usr/bin/env python3
"""Compare two release builds of the same CLI on a disposable 2,000-file tree.

    python3 engine/bench/exclusions.py /path/to/oce-before /path/to/oce-after

Uses 8 workers, warm filesystem metadata, 12 alternating A/B pairs per setting.
Times include launching the CLI and decoding its result. This is an opt-in measurement,
not a CI speed gate. Only the generated tree is scanned; settings use a temporary home.
"""
import argparse
import json
import os
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()
    programs = [p.resolve(strict=True) for p in (args.before, args.after)]

    with tempfile.TemporaryDirectory(prefix="oc-exclusion-bench-") as tmp:
        home = Path(tmp).resolve()
        tree = home / "size-fixture"
        excluded = [home / "other" / f"excl{i:02d}" for i in range(16)]
        for root in excluded:
            root.mkdir(parents=True)
        for folder in range(40):
            sub = tree / f"part{folder:02d}"
            sub.mkdir(parents=True)
            for file in range(50):
                (sub / f"sample{file:02d}").write_bytes(b"x")
        env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), OC_THREADS="8",
                   APPDATA=str(home / "AppData/Roaming"), LOCALAPPDATA=str(home / "AppData/Local"))

        def run(i, *cli_args):
            output = subprocess.run([programs[i], *cli_args], cwd=home, env=env,
                                    check=True, capture_output=True, timeout=30)
            return json.loads(output.stdout)

        report = lambda i: run(i, "size", "--json", tree)["report"]
        for count in (0, 1, 16):
            paths = [str(p) for p in excluded[:count]]
            settings = run(0, "call", json.dumps({"op": "set_exclusions", "paths": paths}))
            assert settings["ok"], settings
            expected = report(0)
            assert expected["files"] == 2000 and expected["errors"] == 0 and not expected["cancelled"], expected
            assert report(1) == expected
            samples = [[], []]
            for pair in range(12):
                for i in (0, 1) if pair % 2 == 0 else (1, 0):
                    start = time.perf_counter_ns()
                    actual = report(i)
                    samples[i].append((time.perf_counter_ns() - start) / 1e6)
                    assert actual == expected, actual
            print(json.dumps({"exclusions": count, "files": expected["files"], "bytes": expected["bytes"],
                              "dirs": expected["dirs"], "paired_runs": 12,
                              "before_median_ms": round(statistics.median(samples[0]), 3),
                              "after_median_ms": round(statistics.median(samples[1]), 3),
                              "samples_ms": [[round(v, 3) for v in group] for group in samples]}),
                  flush=True)


if __name__ == "__main__":
    main()
