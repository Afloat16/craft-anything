"""Run three exact Engine tests on an unchanged native Windows main checkout."""

import json
import os
import platform
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


SOURCE = "6c7d1f07f9f33643714bd203e1e004f04481f28e"
TREE = "9c00912c154b0846e648693e817dc8eb1033b375"
TOOLCHAIN = "1.100.1"
GATE_PIN = "b2726eb1defb6eccdfad920cc6988e1e3ec1c3c9"
FONTS_PIN = "b076417b5880bd4154bd22f00695b1d28c6bea83"
SUMMARY = re.compile(r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
TESTS = [
    ("records-readonly", ["--lib"], "tools::interaction_tools::tests::a_command_that_only_reads_the_projects_records_is_a_command_and_one_that_may_write_them_is_not"),
    ("indirect-delete", ["--lib"], "tools::interaction_tools::tests::auto_mode_refuses_a_moved_or_indirect_delete"),
    ("project-analysis-stop", ["--test", "deep_stop_for"], "stopping_it_for_its_project_ends_it_and_keeps_the_project"),
]


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def capture(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, text=True, encoding="utf-8").strip()


def git(*args, cwd=None):
    return capture("git", *args, cwd=cwd)


def source_guard(phase, full=True):
    require(git("rev-parse", "HEAD") == SOURCE, phase + ": unexpected HEAD")
    require(git("rev-parse", "HEAD^{tree}") == TREE, phase + ": unexpected source tree")
    require(git("write-tree") == TREE, phase + ": index differs from source tree")
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    subprocess.run(["git", "diff", "--cached", "--exit-code", "--no-ext-diff"], check=True)
    if full:
        untracked = git("ls-files", "--others", "--exclude-standard")
        require(not untracked, phase + ": nonignored untracked source files: " + untracked)
    print("SOURCE_CHECK", phase, SOURCE, TREE, "clean" if full else "tracked clean", flush=True)


def prepare_fonts(root, runner_temp):
    fonts = root / "craft-fonts"
    require(fonts.is_dir() and not fonts.is_symlink(), "pinned craft-fonts checkout missing")
    require(Path(git("rev-parse", "--show-toplevel", cwd=fonts)).resolve() == fonts.resolve(), "craft-fonts is not its own checkout")
    require(git("rev-parse", "HEAD", cwd=fonts) == FONTS_PIN, "unexpected craft-fonts commit")
    require(not git("status", "--porcelain", "--untracked-files=all", cwd=fonts), "craft-fonts checkout is not clean")
    require(os.environ.get("CRAFT_FONTS_REQUIRED") == "1", "required-font build guard is absent")
    suffix = Path(os.environ["CRAFT_FONTS_DIR"]).resolve().relative_to(fonts.resolve())
    destination = Path(tempfile.mkdtemp(prefix="main-baseline-fonts-", dir=runner_temp)) / "craft-fonts"
    shutil.move(str(fonts), str(destination))
    os.environ["CRAFT_FONTS_DIR"] = str(destination / suffix)
    require(git("rev-parse", "HEAD", cwd=destination) == FONTS_PIN, "moved craft-fonts commit changed")
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
    print("PINNED_FONTS", FONTS_PIN, "verified and moved to RUNNER_TEMP", flush=True)


def run_test(label, target, name, logs):
    source_guard("before-" + label)
    args = ["cargo", "test", "--locked", "-p", "craft-anything-engine", *target, name, "--", "--exact", "--test-threads=1"]
    print("RUN_EXACT_TEST", label, " ".join(args), flush=True)
    started = time.monotonic()
    summaries = []
    named_results = []
    with (logs / (label + ".log")).open("w", encoding="utf-8") as log:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", bufsize=1)
        require(process.stdout is not None, label + ": missing output pipe")
        for line in process.stdout:
            log.write(line)
            log.flush()
            print(line, end="", flush=True)
            if match := SUMMARY.search(line):
                summaries.append({"status": match[1], "passed": int(match[2]), "failed": int(match[3]), "ignored": int(match[4])})
            if line.strip() in ("test " + name + " ... ok", "test " + name + " ... FAILED"):
                named_results.append(line.strip())
        returncode = process.wait()
    source_guard("after-" + label)
    count = sum(result["passed"] + result["failed"] for result in summaries)
    ignored = sum(result["ignored"] for result in summaries)
    executed = len(summaries) == 1 and count == 1 and ignored == 0 and len(named_results) == 1
    result = {
        "label": label, "test": name, "command": args, "returncode": returncode,
        "exact_test_executed": executed, "executed_count": count, "ignored_count": ignored,
        "passed": returncode == 0 and executed and summaries[0]["passed"] == 1,
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "test_summaries": summaries, "named_results": named_results,
    }
    print("BASELINE_TEST_RESULT", json.dumps(result), flush=True)
    return result


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    require(os.environ.get("RUNNER_OS") == "Windows" and platform.system() == "Windows", "a native Windows runner is required")
    root = Path.cwd().resolve()
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = runner_temp / "main-windows-engine-baseline-logs"
    require(Path(__file__).resolve().is_relative_to(runner_temp) and not Path(__file__).resolve().is_relative_to(root), "harness must be outside the tested source")
    logs.mkdir(parents=True, exist_ok=True)
    report = {"source": SOURCE, "tree": TREE, "gate_definition": GATE_PIN, "fonts": FONTS_PIN, "runner_os": os.environ["RUNNER_OS"], "architecture": platform.machine(), "tests": [], "status": "FAIL"}
    final_guard = False
    try:
        source_guard("checkout", full=False)
        prepare_fonts(root, runner_temp)
        source_guard("bootstrap-complete")
        rustc = capture("rustc", "--version", "--verbose")
        require(rustc.splitlines()[0].startswith("rustc " + TOOLCHAIN + " "), "unexpected Rust toolchain")
        report["rustc"] = rustc
        report["cargo"] = capture("cargo", "--version")
        print("TOOLCHAIN", rustc, report["cargo"], sep="\n", flush=True)
        for label, target, name in TESTS:
            # Keep every test's real exit status; a failure does not skip later tests.
            report["tests"].append(run_test(label, target, name, logs))
        if len(report["tests"]) == len(TESTS) and all(result["passed"] for result in report["tests"]):
            report["status"] = "PASS"
    except Exception as error:
        report["error"] = str(error)
        print("BASELINE_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            source_guard("final")
            final_guard = True
        except Exception as error:
            report["status"] = "FAIL"
            report["final_guard_error"] = str(error)
            print("FINAL_SOURCE_ERROR", str(error), flush=True)
        report["final_source_guard_passed"] = final_guard
        report["executed_count"] = sum(result["executed_count"] for result in report["tests"])
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("BASELINE_SUMMARY", json.dumps(report), flush=True)
        if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
            with Path(summary_path).open("a", encoding="utf-8") as summary:
                summary.write(f"## Unchanged-main Windows Engine baseline: {report['status']}\n\n")
                summary.write(f"Source: `{SOURCE}`  \nTree: `{TREE}`  \nRust: `{TOOLCHAIN}`\n\n")
                summary.write("| Exact test | Result | Executed |\n| --- | --- | --- |\n")
                for result in report["tests"]:
                    summary.write(f"| {result['test']} | {'PASS' if result['passed'] else 'FAIL'} (exit {result['returncode']}) | {result['executed_count']} |\n")
                summary.write(f"\nFinal source/tree/index/clean guard: {'PASS' if final_guard else 'FAIL'}.\n")
                summary.write("\nA failing test makes this job fail; expected baseline failures are not converted into success.\n")
    return 0 if report["status"] == "PASS" and final_guard else 1


if __name__ == "__main__":
    sys.exit(main())
