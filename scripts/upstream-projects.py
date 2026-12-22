"""Build one pinned upstream project, undo real fixes, and compare Sieve with full runs.

Usage: upstream-projects.py record|compare PROJECTS_JSON REPO WORK_DIR RECORDS_TAR, with `sieve`
on PATH. This runs the project's own build scripts: use a disposable machine without credentials.
`record` runs every test with `sieve run --ci --full` and packs what a CI cache would keep;
`compare`, on another machine, restores that into fresh clones for its `--ci` runs.
Exits 1 on a missed failure, a red baseline, or a pinned fix that no longer fails a test.
"""
import glob, json, os, re, shutil, subprocess, sys, tarfile, time
import xml.etree.ElementTree as ET
from collections import Counter

action, projects, name, work, archive = sys.argv[1:]
assert action in ("record", "compare"), action
# Records and their evidence, never run state; as in `CACHED` in tests/records.rs.
CACHED = ["records", "snapshots", "settings", "contexts", "classpaths", "timings.json", "shared.json"]
p = next(x for x in json.load(open(projects)) if x["repo"] == name)
root, out = os.path.join(work, "project"), os.path.join(work, "results")
os.makedirs(out, exist_ok=True)
maven = p["tool"] == "maven"
exe = "mvn" if maven else os.path.join(root, "gradlew")
flags = ("-B -ntp -fae -Drat.skip -Dcheckstyle.skip -Denforcer.skip -Djacoco.skip -Dspotbugs.skip -Dpmd.skip "
         "-Dlicense.skip -Dspotless.check.skip -Dspotless.apply.skip -Danimal.sniffer.skip -Dfmt.skip -Dgpg.skip "
         "-Dmaven.javadoc.skip -Dmaven.source.skip").split() if maven else ["--continue"]
tasks = ["--task", "clean", "--task", p["task"]]
result = dict(repo=name, sha=p["sha"], tool=p["tool"], regressions=[])


def run(tag, cmd, limit=1200, at=root):
    start = time.monotonic()
    with open(os.path.join(out, tag + ".log"), "wb") as log:
        try:
            code = subprocess.run(cmd, cwd=at, stdout=log, stderr=log, stdin=subprocess.DEVNULL, timeout=limit).returncode
        except subprocess.TimeoutExpired:
            code = "timeout"
    print(f"{tag}: exit {code} in {time.monotonic() - start:.0f}s", flush=True)
    return code, round(time.monotonic() - start, 1)


def git(*args, **kw):
    return subprocess.run(["git", "-c", "user.name=ci", "-c", "user.email=ci@example.invalid", *args],
                          cwd=root, check=True, capture_output=True, **kw).stdout


def read(path):
    """Reports can hold characters XML 1.0 forbids, raw or as references."""
    text = open(path, encoding="utf-8", errors="replace").read()
    ok = lambda c: c in (9, 10, 13) or 32 <= c < 0xD800 or 0xE000 <= c < 0xFFFE or c >= 0x10000
    text = re.sub(r"&#(x[0-9a-fA-F]+|[0-9]+);", lambda m: m[0] if ok(int(m[1][1:], 16) if m[1][0] == "x" else int(m[1])) else "?", text)
    return ET.fromstring("".join(c if ok(ord(c)) else "?" for c in text).encode())


def cases(at):
    ran, failed = [], []
    for path in glob.glob(at + "/**/TEST-*.xml", recursive=True):
        if "/junitreports/" in path:
            continue  # TestNG's own copy of Surefire's reports, which only `clean` removes.
        for case in read(path).iter("testcase"):
            if case.find("skipped") is not None:
                continue
            key = re.sub(r"@[0-9a-f]{4,8}\b", "@", f"{case.get('classname')}#{case.get('name')}")
            ran.append(key)
            if case.find("failure") is not None or case.find("error") is not None:
                failed.append(key)
    return len(ran), sorted(failed)


def sieve(tag, *mode, at=root):
    path = os.path.join(out, tag + ".json")
    local = "--records" in mode or "--ci" in mode  # Local mode takes native goals after `--` and never needs `clean`.
    args = [*([p["task"]] if maven else []), *flags] if local else flags
    code, seconds = run(tag, ["sieve", "run", "--workspace", at, "--executable", exe if maven else os.path.join(at, "gradlew"), *mode,
                               *([] if local else tasks), "--output", path, "--", *args], at=at)
    count, failed = cases(at)
    data = json.load(open(path)) if os.path.exists(path) else {}
    return code, seconds, count, failed, data


def pull(tag, diff):
    """A pull request's run: a fresh clone at another path, the shared records, and the edit."""
    at = os.path.join(work, "pull")
    shutil.rmtree(at, ignore_errors=True)
    subprocess.run(["git", "-c", "advice.detachedHead=false", "clone", "-q", root, at], check=True)
    # Builds can pass the remote's URL to the tests; runners of one repository share it.
    subprocess.run(["git", "remote", "set-url", "origin", url], cwd=at, check=True)
    start = time.monotonic()
    with tarfile.open(archive) as tar:
        tar.extractall(at, filter="data")
    restore = round(time.monotonic() - start, 1)
    # A consumer commits impact.json once; both machines must have derived the same one here.
    same = not subprocess.run(["git", "diff", "--name-only"], cwd=at, check=True, capture_output=True).stdout
    subprocess.run(["git", "apply", "-R", "-"], cwd=at, check=True, input=diff)
    code, seconds, count, failed, data = sieve(tag, "--ci", at=at)
    reasons = Counter(re.split(r"[:;(]", r)[0].strip() for r in data.get("reasons", {}).values())
    return code, seconds, count, failed, dict(restore_seconds=restore, same_config=same, skipped=len(data.get("skipped", [])),
                                              reason=data.get("reason"), reasons=dict(reasons.most_common(8)))


def finish(verdict):
    result["verdict"] = verdict
    json.dump(result, open(os.path.join(out, "summary.json"), "w"), indent=1)
    b = result.get("baseline", {})
    text = f"### {name}: {verdict}\n\nBaseline {b.get('cases')} cases in {b.get('seconds')} s, modules {result.get('modules')}\n\n"
    if result["regressions"]:
        text += ("| Fix undone | Outcome | Mode | Failing classes (missed) | Selected / full cases | Selected / full s | Local mode | Cases | s | CI records | Cases | s |\n"
                 "|---|---|---|---|---|---|---|---|---|---|---|---|\n")
        for r in result["regressions"]:
            s, l, c = r.get("selected", {}), r.get("records", {}), r.get("ci", {})
            text += (f"| {r['sha'][:10]} {r['msg'].replace('|', '/')} | {r['outcome']} | {r.get('mode')} | {len(r.get('failed_classes', []))} ({len(r.get('missed', []))}) "
                     f"| {s.get('cases', '-')} / {r.get('cases')} | {s.get('seconds', '-')} / {r.get('seconds')} "
                     f"| {l.get('outcome', '-')} | {l.get('cases', '-')} | {l.get('seconds', '-')} "
                     f"| {c.get('outcome', '-')} | {c.get('cases', '-')} | {c.get('seconds', '-')} |\n")
        c = result["ci_recording"]
        text += f"\nCI records: {c['cases']} cases recorded in {c['seconds']} s on another runner, {c['bytes'] / 1e6:.1f} MB packed\n"
    print(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        open(os.environ["GITHUB_STEP_SUMMARY"], "a").write(text)
    sys.exit(verdict != "caught")


url = p.get("url", f"https://github.com/{name}.git")
subprocess.run(["git", "clone", "-q", "--no-checkout", url, root], check=True)
git("checkout", "-q", "--detach", p["sha"])
if p.get("java"):
    os.environ["JAVA_HOME"] = os.environ[f"JAVA_HOME_{p['java']}_X64"]
if p.get("enable_reports"):  # The project turns its XML reports off.
    pom = open(root + "/pom.xml").read()
    assert pom.count("<disable>true</disable>") == 1
    open(root + "/pom.xml", "w").write(pom.replace("<disable>true</disable>", "<disable>false</disable>"))
# Fill the dependency cache first; shared runners are often rate-limited.
for attempt in range(3):
    code, _ = run(f"prime-{attempt}", [exe, "test-compile" if maven else "testClasses", *flags])
    if code == 0:
        break
    time.sleep(30)
code, _ = run("init", ["sieve", "init", "--workspace", root, "--tool", p["tool"], "--executable", exe, "--", *(flags if maven else [])])
if code != 0:
    finish("init failed")
config = json.load(open(root + "/impact.json"))
result["modules"], result["build_edits"] = len(config["modules"]), [
    l for l in git("status", "--porcelain").decode().splitlines() if "impact.json" not in l]
config["class_level"] = True
json.dump(config, open(root + "/impact.json", "w"), indent=2)
git("add", "-Af", "impact.json")
git("commit", "-qam", "Configure Sieve")
if action == "record":
    code, seconds, count, failed, _ = sieve("ci-record", "--ci", "--full")
    if code != 0 or failed:  # Like a rerun of the default branch's job.
        code, seconds, count, failed, _ = sieve("ci-record-retry", "--ci", "--full")
    json.dump(dict(exit=code, seconds=seconds, cases=count, failed=failed[:30]), open(os.path.join(work, "recording.json"), "w"))
    os.makedirs(os.path.dirname(os.path.abspath(archive)), exist_ok=True)
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(os.path.join(root, "impact.json"), "impact.json")
        tar.add(os.path.join(work, "recording.json"), ".sieve/recording.json")
        for entry in CACHED:
            if os.path.exists(os.path.join(root, ".sieve", entry)):
                tar.add(os.path.join(root, ".sieve", entry), ".sieve/" + entry)
    print(f"{name}: recorded {count} cases, exit {code}, {os.path.getsize(archive)} bytes")
    sys.exit(code != 0 or bool(failed) or not count)
with tarfile.open(archive) as tar:
    result["ci_recording"] = dict(json.load(tar.extractfile(".sieve/recording.json")), bytes=os.path.getsize(archive))
# Observation reads every native report, so a green project it cannot read fails here.
code, seconds, count, failed, data = sieve("baseline", "--full", "--observe")
result["baseline"] = dict(exit=code, seconds=seconds, cases=count, failed=failed[:30], dirty=git("status", "--porcelain").decode().splitlines()[:10])
if code != 0 or failed or not count:
    code, _, count, again, _ = sieve("baseline-retry", "--full", "--observe")
    result["baseline"]["retry"] = dict(exit=code, cases=count, failed=again[:30])
    if code != 0 or again or not count:
        finish("red baseline")
git("checkout", "-q", "--", ".")
for i, fix in enumerate(p["fixes"]):
    entry = dict(sha=fix["sha"], msg=fix["msg"])
    result["regressions"].append(entry)
    diff = git("diff", fix["sha"] + "^", fix["sha"], "--", *fix["main"])
    git("apply", "-R", "-", input=diff)
    code, seconds, count, failed, _ = sieve(f"fix{i}-full", "--full")
    entry.update(exit=code, seconds=seconds, cases=count, failed=failed[:30], failed_classes=sorted({k.split("#")[0] for k in failed}))
    if not failed:
        entry["outcome"] = "does not build" if code else "no test fails"
    else:
        code2, seconds2, count2, failed2, data = sieve(f"fix{i}-selected", "--base", "HEAD")
        lost = list((Counter(failed) - Counter(failed2)).elements())
        entry.update(mode=data.get("mode"), reason=data.get("reason"), missed=lost)
        entry["selected"] = dict(exit=code2, seconds=seconds2, cases=count2, extra=list((Counter(failed2) - Counter(failed)).elements()))
        entry["outcome"] = "MISSED" if lost else "caught" if failed == failed2 and code == code2 else "caught, outcomes differ"
        # Local mode: a green run records what each test does, then the same edit follows.
        git("checkout", "-q", "--", ".")
        code3, seconds3, count3, red, _ = sieve(f"fix{i}-record", "--records")
        git("apply", "-R", "-", input=diff)
        code4, seconds4, count4, failed4, data = sieve(f"fix{i}-records", "--records")
        lost = list((Counter(failed) - Counter(failed4)).elements())
        entry["records"] = dict(
            green=dict(exit=code3, seconds=seconds3, cases=count3, failed=red[:30]), exit=code4, seconds=seconds4,
            cases=count4, missed=lost, extra=list((Counter(failed4) - Counter(failed)).elements())[:30], reason=data.get("reason"),
            outcome="MISSED" if lost else "not green" if code3 or red else "caught")
        if lost:
            entry["outcome"] = "MISSED by local mode"
        code5, seconds5, count5, failed5, data = pull(f"fix{i}-ci", diff)
        lost = list((Counter(failed) - Counter(failed5)).elements())
        recording = result["ci_recording"]
        entry["ci"] = dict(
            data, exit=code5, seconds=seconds5, cases=count5, missed=lost, extra=list((Counter(failed5) - Counter(failed)).elements())[:30],
            outcome="MISSED" if lost else "not green" if recording["exit"] or recording["failed"]
            else "config differs" if not data["same_config"] else "caught" if data["skipped"] else "caught, nothing skipped")
        if lost:
            entry["outcome"] = "MISSED by CI records"
    git("checkout", "-q", "--", ".")
finish(next((r["outcome"] for r in result["regressions"] if r["outcome"] != "caught"), "caught"))
