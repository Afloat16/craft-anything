"""Exercise scoped production reversions without changing regression code."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


def require(value, message):
    if not value:
        raise RuntimeError(message)


def test_hashes():
    paths = subprocess.check_output(["git", "ls-files", "*.rs"], text=True).splitlines()
    result = {}
    for name in paths:
        path = Path(name)
        if "test" in path.name or "tests" in path.parts:
            result[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    notes = Path("crates/ai/src/rebuild/notes.rs").read_text(encoding="utf-8")
    marker = "#[cfg(test)]\nmod tests"
    require(notes.count(marker) == 1, "expected the existing inline notes test module")
    result["notes.rs:inline-tests"] = hashlib.sha256(notes[notes.index(marker):].encode()).hexdigest()
    return result


def mutate(source, edits):
    changed = dict(source)
    for edit in edits:
        path = edit["path"]
        text = changed[path].decode("utf-8")
        old, new = edit["old"], edit["new"]
        if name := edit.get("function"):
            token = "fn " + name + "("
            require(text.count(token) == 1, "function must be unique: " + name)
            start = text.rfind("\n", 0, text.index(token)) + 1
            end = text.index("\n}", start) + 2
        else:
            start, end = 0, len(text)
        section = text[start:end]
        require(section.count(old) == 1, "production mutation anchor must be unique: " + edit["label"])
        changed[path] = (text[:start] + section.replace(old, new, 1) + text[end:]).encode("utf-8")
    return changed


def main():
    require(len(sys.argv) == 2 and sys.argv[1] == "ai", "expected ai control group")
    plan = json.loads(Path(__file__).with_name("lifecycle-review-negative-specs.json").read_text(encoding="utf-8"))
    require(plan and all(scope["package"] == "craft-anything-ai" for scope in plan), "missing AI negative-control plan")
    originals = {edit["path"]: Path(edit["path"]).read_bytes() for scope in plan for edit in scope["edits"]}
    unchanged_tests = test_hashes()
    tests_fingerprint = hashlib.sha256(json.dumps(unchanged_tests, sort_keys=True).encode()).hexdigest()
    print("NEGATIVE_CONTROL_TEST_HASHES", len(unchanged_tests), "files/sections", tests_fingerprint, flush=True)
    reports = []
    for scope in plan:
        report = {"label": scope["label"], "tests": [], "all_runtime_failures": False}
        try:
            patched = mutate(originals, scope["edits"])
            for path, data in patched.items():
                Path(path).write_bytes(data)
            require(test_hashes() == unchanged_tests, "production reversion changed regression bytes")
            print("NEGATIVE_CONTROL_DIFF_BEGIN", scope["label"], flush=True)
            subprocess.run(["git", "diff", "--no-ext-diff"], check=True)
            print("NEGATIVE_CONTROL_DIFF_END", scope["label"], flush=True)
            for test in scope["tests"]:
                command = ["cargo", "test", "--locked", "-p", scope["package"], "--lib", test["name"], "--", "--exact", "--nocapture"]
                result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
                print(result.stdout, flush=True)
                runtime = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;", result.stdout) is not None
                runtime = runtime and test["name"] + " ... FAILED" in result.stdout
                panics = re.findall(r"thread [^\n]*panicked at [^\n]*\n([^\n]*)", result.stdout)
                expected = bool(panics) and test["first_panic"] in panics[0]
                observed = {"test": test["name"], "returncode": result.returncode, "single_runtime_failure": runtime, "first_panic": panics[0] if panics else None, "expected_first_panic": expected}
                report["tests"].append(observed)
                print("NEGATIVE_CONTROL_INVOCATION", scope["label"], json.dumps(observed), flush=True)
            report["all_runtime_failures"] = bool(report["tests"]) and all(test["single_runtime_failure"] and test["expected_first_panic"] for test in report["tests"])
            require(report["all_runtime_failures"], "expected an executed regression assertion, not compilation, zero tests or a different failure")
        except Exception as error:
            report["error"] = str(error)
        finally:
            for path, data in originals.items():
                Path(path).write_bytes(data)
            require(all(Path(path).read_bytes() == data for path, data in originals.items()), "source not restored byte-for-byte")
            require(test_hashes() == unchanged_tests, "regression bytes changed after restoration")
            subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
            print("NEGATIVE_CONTROL_RESTORATION", scope["label"], "source restored byte for byte", flush=True)
            print("NEGATIVE_CONTROL_RESULT", json.dumps(report), flush=True)
            reports.append(report)
    print("NEGATIVE_CONTROL_COMPLETE", json.dumps(reports), flush=True)
    return 0 if len(reports) == len(plan) and all(report["all_runtime_failures"] and "error" not in report for report in reports) else 1


if __name__ == "__main__":
    sys.exit(main())
