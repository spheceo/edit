"""Check the published observations without reading any project, contacting Edit or rendering media."""

import csv
import math
from pathlib import Path

RESULTS = Path(__file__).resolve().parent / "results"


def rows(name):
    with (RESULTS / f"{name}.csv").open(encoding="utf-8", newline="") as source:
        for row in csv.DictReader(source):
            if None in row or None in row.values():
                raise ValueError(f"Malformed row in {name}")
            yield row


def index(name, key):
    result = {}
    for row in rows(name):
        if row[key] in result:
            raise ValueError(f"Duplicate {key} in {name}")
        result[row[key]] = row
    return result


def check(condition, message):
    if not condition:
        raise ValueError(message)


def episodes():
    times = index("episodes-timing", "run")
    decoded = index("episodes-validation", "run")
    check(times.keys() == decoded.keys() and len(times) == 12, "Missing episode run")
    for run, row in times.items():
        frames = int(row["frames"])
        duration = frames / 30
        wall = float(row["wall_s"])
        art = float(row["new_art_s"] or 0)
        check(abs(duration - float(row["duration_s"])) < 0.001, f"{run} clock")
        check(abs(wall + art - float(row["sequential_s"])) < 0.002, f"{run} graphics")
        check(int(decoded[run]["decoded"]) == frames, f"{run} frame count")
        for field in ("decode_errors", "duplicate", "dropped", "pts_max_us", "dts_gaps"):
            check(float(decoded[run][field]) == 0, f"{run} {field}")
    for run in ("A-full-v17", "A-full-v23", "B-full-v25", "C-full-v21", "D-full-v27"):
        row = times[run]
        total = float(row["sequential_s"])
        share = float(row["new_art_s"] or 0) / total
        print(f"{run}  {total:8.3f} s  {row['graphics']:7s}  "
              f"{share:5.1%} measured art  {int(row['frames']) / (30 * total):.2f}x playback")


def comparisons():
    runs = index("full-runs", "job")
    pairs = index("full-pairs", "comparison")
    for project, version in (("B", "v25"), ("D", "v27")):
        base = runs[f"original-{project}-full1"]
        trial = runs[f"{project}-full-{version}"]
        pair = pairs[f"whole-{project}-{version}-1"]
        check(base["method"] == "Share" and trial["method"] == "CPU", "Wrong arms")
        check(base["frames"] == trial["frames"] == pair["vmaf_frames"], "Coverage mismatch")
        check(pair["stride"] == "1", "Subsampled quality result")
        ratio = float(base["wall_s"]) / float(trial["wall_s"])
        check(math.isclose(ratio, float(pair["elapsed_ratio"]), abs_tol=0.0001), "Speed ratio")
        print(f"{project}  {ratio:.1f}x vs Share  {pair['low90']} frames below 90 VMAF")
    for row in rows("portable-episodes"):
        check(row["frames"] == runs[row["baseline"]]["frames"], "Wrong portable baseline")
        check(float(row["export_s"]) < float(row["export_and_checks_s"]), "Missing checks")
    layers = index("graphic-rollup", "test")
    for label, reference, file, trial in (
        ("A", "fx-A-4", "pipe", "canvas-pipe7"),
        ("C", "fx-C-4", "board", "canvas-board3"),
    ):
        old = layers[reference]
        new = index(f"canvas-{file}-clocks", "job")[trial]
        check(old["frames"] == new["frames"] and new["case"] == "full", "Layer duration")
        ratio = float(old["wall"]) / float(new["wall_s"])
        print(f"{label}  {ratio:.2f}x isolated layer only")


def reviews():
    checks = index("review-hour", "method")
    check(set(checks) == {"control", "cpu", "select", "shared", "rolling"}, "Missing review")
    for arm, row in checks.items():
        samples = int(row["text_samples"]) + int(row["face_samples"])
        check(samples == 11084 and int(row["issues"]) == 27, f"{arm} readings")
        for key in ("pending", "unread", "clear", "movie_written"):
            check(row[key] == "0", f"{arm} {key}")
        if arm != "control":
            groups = [item for item in rows("review-equality") if item["method"] == arm]
            check(sum(int(item["same"]) for item in groups) == 27, f"{arm} findings")
            for item in groups:
                check(item["control"] == item["candidate"] == item["same"], f"{arm} equality")
    print("Five review runs held delivery. All 27 findings remained open.")
    for row in rows("technical-hour"):
        check(row["decoded"] == row["frames"] == "108000", "Technical hour frame count")
        check(float(row["movie_s"]) < float(row["plus_verification_s"]), "Technical hour clock")


if __name__ == "__main__":
    episodes()
    comparisons()
    reviews()
