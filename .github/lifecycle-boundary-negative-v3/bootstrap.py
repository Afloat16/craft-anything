"""Run production-only negative controls outside an immutable source checkout."""

import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    harness = Path(__file__).resolve().parent
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    root = Path.cwd().resolve()
    if not harness.is_relative_to(runner_temp) or harness.is_relative_to(root):
        raise RuntimeError("negative harness must be outside the source, in RUNNER_TEMP")
    spec = importlib.util.spec_from_file_location("lifecycle_source_guard", harness / "source_guard.py")
    if spec is None or spec.loader is None:
        raise RuntimeError("source guard module is missing")
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    source = os.environ["LIFECYCLE_SOURCE_SHA"]
    tree = os.environ["LIFECYCLE_SOURCE_TREE"]
    helper.require(re.fullmatch(r"[0-9a-f]{40}", source) is not None, "source must be a complete SHA")
    helper.require(re.fullmatch(r"[0-9a-f]{40}", tree) is not None, "tree must be a complete SHA")
    helper.require(os.environ.get("RUNNER_OS") == "Linux", "negative controls run only on Linux")
    logs = Path(os.environ["LIFECYCLE_LOG_DIR"]).resolve()
    helper.require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root), "logs must be outside source, in RUNNER_TEMP")
    logs.mkdir(parents=True, exist_ok=True)
    cases = harness / "cases.json"
    data = json.loads(cases.read_text(encoding="utf-8"))
    helper.require(data.get("candidate_source") == source and data.get("candidate_tree") == tree, "negative controls target a different candidate")
    helper.require(len(data.get("cases", [])) == 27, "expected all 27 production-only controls")
    report = {"source": source, "tree": tree, "expected_controls": 27, "status": "FAIL"}
    final_guard = False
    try:
        helper.source_guard(source, tree, "checkout", full=False)
        helper.prepare_fonts(root, runner_temp)
        helper.source_guard(source, tree, "negative-bootstrap-complete")
        rustc = helper.capture("rustc", "--version", "--verbose")
        helper.require(rustc.splitlines()[0].startswith("rustc " + helper.TOOLCHAIN + " "), "unexpected Rust toolchain")
        print("TOOLCHAIN", rustc, helper.capture("cargo", "--version"), sep="\n", flush=True)
        result = subprocess.run([sys.executable, str(harness / "runner.py"), "--cases", str(cases), "--source", source, "--tree", tree, "--log-dir", str(logs / "controls")])
        report["negative_process_returncode"] = result.returncode
        helper.source_guard(source, tree, "after-all-negative-controls")
        helper.require(result.returncode == 0, "negative-control validation failed; expected panics alone are insufficient without restored positives")
        report["status"] = "PASS"
    except Exception as error:
        report["error"] = str(error)
        print("NEGATIVE_BOOTSTRAP_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            helper.source_guard(source, tree, "negative-final")
            final_guard = True
        except Exception as error:
            report["status"] = "FAIL"
            report["final_guard_error"] = str(error)
        report["final_source_guard_passed"] = final_guard
        (logs / "bootstrap-summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("NEGATIVE_BOOTSTRAP_SUMMARY", json.dumps(report), flush=True)
    return 0 if report["status"] == "PASS" and final_guard else 1


if __name__ == "__main__":
    sys.exit(main())
