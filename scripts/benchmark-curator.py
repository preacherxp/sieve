#!/usr/bin/env python3
"""Time Apache Curator's unit job on real fixes and check a reversed fix."""
import argparse
import json
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time
import xml.etree.ElementTree as ET


TIP = "0d09f025051f3a4def75bdeb472b0e7a20a0b12b"
REVISIONS = {"watcher": TIP, "barrier": TIP + "~3", "leak": TIP + "~5",
             "regression": TIP, "barrier-regression": TIP + "~2"}
WATCHER = "curator-recipes/src/main/java/org/apache/curator/framework/recipes/watch/PersistentWatcher.java"
BARRIER = "curator-recipes/src/main/java/org/apache/curator/framework/recipes/barriers/DistributedDoubleBarrier.java"
REGRESSIONS = {"regression": ("HEAD^", WATCHER), "barrier-regression": ("HEAD~2", BARRIER)}
WATCHER_CASES = {"testDelegatingClientWatching", "testDelegatingClientCuratorListenersNotLeaking"}
REQUIRED = {
    "watcher": WATCHER_CASES,
    "regression": WATCHER_CASES,
    "barrier": {"testMultiClient", "testOverSubscribed", "testBasic"},
    "barrier-regression": {"testSpuriousWakeup"},
    "leak": {"testCuratorListenersNotLeaking"},
}
PROJECTS = "!curator-test-zk38,!curator-test-zk37,!curator-test-zk36,!curator-test-zk35"
# Its proxy hides the Surefire mojo from the selector even with caching off.
FLAGS = ["-Ddevelocity.enabled=false"]
MAVEN = ["./mvnw", "-B", "-ntp"]


def inventory(root, destination):
    cases = {}
    flaky = []
    paths = sorted(root.glob("*/target/*-reports/TEST-*.xml"))
    for path in paths:
        module, _, suite, filename = path.relative_to(root).parts
        folder = destination / module / suite
        folder.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, folder / filename)
    for path in paths:
        module, _, suite, _ = path.relative_to(root).parts
        xml = ET.parse(path).getroot()
        totals = dict.fromkeys(["tests", "failures", "errors", "skipped"], 0)
        attempts = []
        initial = {"errors": 0, "failures": 0}
        for case in xml.iter("testcase"):
            key = (module, suite, case.attrib["classname"], case.attrib["name"])
            if not all(key) or key in cases:
                raise ValueError(f"ambiguous test identity: {key}")
            totals["tests"] += 1
            outcomes = [tag for tag in ("failure", "error", "skipped") if case.find(tag) is not None]
            if len(outcomes) > 1:
                raise ValueError(f"ambiguous result: {key}")
            cases[key] = outcomes[0] if outcomes else "passed"
            retries = [node.tag for node in case if node.tag.startswith(("flaky", "rerun"))]
            expected = {"failure": ["rerunFailure"] * 2, "error": ["rerunError"] * 2}
            if retries:
                attempts.append(len(retries))
            if not outcomes and 1 <= len(retries) <= 2 and all(
                    tag in ("flakyError", "flakyFailure") for tag in retries):
                initial["errors" if retries[0] == "flakyError" else "failures"] += 1
                flaky.append([*key, retries])
            elif retries != expected.get(cases[key], []):
                raise ValueError(f"inconsistent retries for {key}: {retries}")
            for tag in outcomes:
                totals[tag if tag == "skipped" else tag + "s"] += 1
        declared = {k: int(xml.attrib[k]) for k in totals}
        if declared != totals:
            # M5 writes the last retry's totals above all original testcases.
            summary = "Tests run: {}, Failures: {}, Errors: {}, Skipped: {},".format(
                totals["tests"], totals["failures"] + initial["failures"],
                totals["errors"] + initial["errors"], totals["skipped"])
            lines = (destination / "verify.log").read_text().splitlines()
            if (attempts and declared == {**totals, "tests": attempts.count(max(attempts)), "skipped": 0}
                    and any(summary in line and line.endswith(" - in " + xml.attrib["name"]) for line in lines)):
                continue
            raise ValueError(f"incomplete report: {path}")
    return {key: status for key, status in cases.items() if status != "skipped"}, flaky


def command(root, log, args, check=True):
    with log.open("w") as stream:
        print(json.dumps(args), file=stream, flush=True)
        start = time.perf_counter()
        result = subprocess.run(args, cwd=root, stdout=stream, stderr=subprocess.STDOUT)
        elapsed = time.perf_counter() - start
    if check and result.returncode:
        raise RuntimeError(f"exit {result.returncode}: {log}")
    return result.returncode, elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, help="local clone of apache/curator containing the pinned window")
    parser.add_argument("change", choices=REVISIONS)
    parser.add_argument("output", type=Path, help="new directory outside the checkout")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True)
    revision = REVISIONS[args.change]
    broken = args.change in REGRESSIONS
    barrier = args.change.startswith("barrier")
    test = "barriers.TestDistributedDoubleBarrier" if barrier else "watch.TestPersistentWatcher"
    expected = {
        ("curator-recipes", "surefire-reports", "org.apache.curator.framework.recipes." + test, name)
        for name in REQUIRED[args.change]
    }
    base = "HEAD" if broken else "HEAD^"
    pairs = []
    excluded = []
    with tempfile.TemporaryDirectory(prefix="curator-") as tmp:
        # Keep all pairs on the same binary even if the working tree is rebuilt.
        sieve = shutil.copy(Path(__file__).resolve().parents[1] / "target/release/sieve", tmp)
        for side in ("full", "selected"):
            root = Path(tmp) / side
            subprocess.run(["git", "clone", "-q", "--no-checkout", str(args.checkout.resolve()), root], check=True)
            subprocess.run(["git", "checkout", "-q", "--detach", revision], cwd=root, check=True)
            if broken:
                source, path = REGRESSIONS[args.change]
                subprocess.run(["git", "restore", "--source", source, "--", path], cwd=root, check=True)
            if side == "selected":
                command(root, out / "init.log", [sieve, "init", "--", *FLAGS])
                config = root / "impact.json"
                config.write_text(json.dumps({**json.loads(config.read_text()), "class_level": True,
                                              "explicit_construction": True}))
                with (root / ".git/info/exclude").open("a") as exclude:
                    exclude.write("\n/impact.json\n")
                shutil.copyfile(config, out / "impact.json")
        # Resolve build dependencies outside measurement. Every timed job still
        # starts with Curator's clean install, and both steps must work offline.
        install = [*MAVEN, "clean", "install", "-DskipTests", *FLAGS]
        command(Path(tmp) / "full", out / "prepare.log", install)
        previous = {}
        for index in range(1 if broken else 3):
            reports = {}
            elapsed = {}
            order = ("full", "selected") if index % 2 else ("selected", "full")
            for side in order:
                root = Path(tmp) / side
                dest = out / f"{index + 1}-{side}"
                dest.mkdir()
                verify = [*MAVEN, "verify"]
                if side == "selected":
                    verify = [sieve, "run", "--base", base, "--task", "verify",
                              "--output", str(dest / "selection.json"), "--"]
                _, setup = command(root, dest / "install.log", [*install, "-o"])
                code, tests = command(root, dest / "verify.log", [*verify, "-o", "-pl", PROJECTS, *FLAGS], False)
                cases, flaky = inventory(root, dest)
                failures = sorted([*key, status] for key, status in cases.items() if status != "passed")
                row = dict(install=setup, verify=tests, seconds=setup + tests, exit=code,
                           cases=len(cases), failures=failures, flaky=flaky)
                if side == "selected":
                    selection = json.loads((dest / "selection.json").read_text())
                    row["mode"] = selection["mode"]
                    row["fallbacks"] = [line for line in (dest / "verify.log").read_text().splitlines()
                                        if "[sieve] every test" in line or "[sieve] cannot select" in line]
                (dest / "result.json").write_text(json.dumps(row, indent=2) + "\n")
                print(dest.name, row, flush=True)
                if not expected <= cases.keys() or code != int(broken) or bool(failures) != broken:
                    raise RuntimeError(f"unexpected verdict: {dest}")
                if broken and {tuple(f[:4]) for f in failures} != expected:
                    raise RuntimeError(f"unexpected regression: {dest}")
                if side in previous and previous[side] != cases:
                    raise RuntimeError(f"unstable inventory: {dest}")
                previous[side] = reports[side] = cases
                if flaky:
                    excluded.append(dest.name)
                else:
                    elapsed[side] = row["seconds"]
            if not reports["selected"].items() <= reports["full"].items():
                raise RuntimeError("selected case or outcome absent from full run")
            for key, status in reports["full"].items():
                if status != "passed" and reports["selected"].get(key) != status:
                    raise RuntimeError(f"missed {status}: {key}")
            if len(elapsed) == 2:
                pairs.append((elapsed["full"], elapsed["selected"]))
        if not broken:
            medians = {side: statistics.median(sample) for side, sample in
                       zip(("full", "selected"), zip(*pairs))}
            hits = sum(s <= 300 and s * 4 <= f for f, s in pairs)
            summary = dict(medians=medians, slower=sum(s > f for f, s in pairs), within_target=hits,
                           usable_pairs=len(pairs), flaky_runs=excluded,
                           meets_timing_goal=len(pairs) == 3 and medians["full"] >= 1200
                           and medians["selected"] <= 300 and hits >= 2)
            (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
            print(summary)
        if excluded:
            raise RuntimeError(f"excluded pairs with flaky tests: {excluded}")


if __name__ == "__main__":
    main()
