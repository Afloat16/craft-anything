"""Run three selected Windows tests on a fixed main; failures remain failures."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


SOURCE = "bb3209f684b1c46c7bb03a7786a9bef06c02738a"
TREE = "8ba5903369c2aff06e02752817cb3370d4bc7492"
TOOLCHAIN = "1.100.1"
GATE_PIN = "b2726eb1defb6eccdfad920cc6988e1e3ec1c3c9"
FONTS_PIN = "b076417b5880bd4154bd22f00695b1d28c6bea83"
ENGINE = "craft-anything-engine"
CASES = [
    {
        "label": "readonly-command-classification",
        "target": ["--lib"],
        "selector": "tools::interaction_tools::tests::a_command_that_only_reads_the_projects_records_is_a_command_and_one_that_may_write_them_is_not",
        "panic_location": "crates/engine/src/tools/interaction_tools.rs:2081:",
        "messages": ['grep -n "routes" craft.json', "left: [System]", "right: [Commands]"],
    },
    {
        "label": "indirect-delete-classification",
        "target": ["--lib"],
        "selector": "tools::interaction_tools::tests::auto_mode_refuses_a_moved_or_indirect_delete",
        "panic_location": "crates/engine/src/tools/interaction_tools.rs:2888:",
        "messages": [r"rm -rf reports/v\ictim"],
    },
    {
        "label": "deep-stop-wait",
        "target": ["--test", "deep_stop_for"],
        "selector": "stopping_it_for_its_project_ends_it_and_keeps_the_project",
        "panic_location": "crates/engine/tests/deep_stop_for.rs:67:",
        "messages": ["the analysis never began waiting"],
    },
]
SUMMARY = re.compile(r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
COMPILER_FAILURE = re.compile(r"error\[E\d+\]|error: could not compile|error: linking with")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(*args, cwd=None):
    return subprocess.check_output(
        ["git", *args], cwd=cwd, text=True, encoding="utf-8"
    ).strip()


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


def font_guard(fonts):
    require(fonts.is_dir() and not fonts.is_symlink(), "pinned font checkout missing")
    require(Path(git("rev-parse", "--show-toplevel", cwd=fonts)).resolve() == fonts.resolve(),
            "fonts must be their own checkout")
    require(git("rev-parse", "HEAD", cwd=fonts) == FONTS_PIN, "unexpected font commit")
    require(not git("status", "--porcelain", "--untracked-files=all", cwd=fonts),
            "font checkout is not clean")


def prepare_fonts(root, runner_temp):
    fonts = root / "craft-fonts"
    font_guard(fonts)
    require(os.environ.get("CRAFT_FONTS_REQUIRED") == "1", "required-font guard is absent")
    suffix = Path(os.environ["CRAFT_FONTS_DIR"]).resolve().relative_to(fonts.resolve())
    destination = Path(tempfile.mkdtemp(prefix="craft-windows-main-baseline-fonts-", dir=runner_temp)) / "craft-fonts"
    shutil.move(str(fonts), str(destination))
    os.environ["CRAFT_FONTS_DIR"] = str(destination / suffix)
    font_guard(destination)
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
    print("PINNED_FONTS", FONTS_PIN, "clean and moved to RUNNER_TEMP", flush=True)
    return destination


def run_case(case, logs):
    source_guard("before-" + case["label"])
    args = ["cargo", "test", "--locked", "-p", ENGINE, *case["target"], case["selector"],
            "--", "--exact", "--nocapture", "--test-threads=1"]
    print("COMMAND_START", json.dumps({"label": case["label"], "command": args}), flush=True)
    started = time.monotonic()
    output = []
    with (logs / (case["label"] + ".log")).open("w", encoding="utf-8") as log:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                   text=True, encoding="utf-8", errors="replace", bufsize=1)
        require(process.stdout is not None, "missing test output pipe")
        for line in process.stdout:
            output.append(line)
            log.write(line)
            log.flush()
            print(line, end="", flush=True)
        returncode = process.wait()
    text = "".join(output)
    running = [int(n) for n in re.findall(r"(?m)^running (\d+) tests?\s*$", text)]
    summaries = [
        {"status": status, "passed": int(passed), "failed": int(failed), "ignored": int(ignored)}
        for status, passed, failed, ignored in SUMMARY.findall(text)
    ]
    one = running == [1] and len(summaries) == 1
    summary = summaries[0] if len(summaries) == 1 else {}
    # With --nocapture, test output can separate the name from its trailing "ok".
    started_name = re.search(r"(?m)^test " + re.escape(case["selector"]) + r" \.\.\.(?:\s|$)", text) is not None
    failed_name = re.search(r"(?m)^\s*" + re.escape(case["selector"]) + r"\s*$", text) is not None
    compile_failure = COMPILER_FAILURE.search(text) is not None
    panic_matches = list(re.finditer(r"panicked at ([^\r\n]+:\d+:\d+):", text))
    panics = [match.group(1) for match in panic_matches]
    first_panic = ""
    if panic_matches:
        end = panic_matches[1].start() if len(panic_matches) > 1 else len(text)
        first_panic = text[panic_matches[0].end():end]
    actual_panic = (returncode == 101 and not compile_failure and one and failed_name and bool(panics)
                    and summary == {"status": "FAILED", "passed": 0, "failed": 1, "ignored": 0})
    location_matches = bool(panics) and case["panic_location"] in panics[0].replace("\\", "/")
    message_matches = {message: message in first_panic for message in case["messages"]}
    expected_panic = actual_panic and location_matches and all(message_matches.values())
    passed = (returncode == 0 and not compile_failure and one and started_name
              and summary == {"status": "ok", "passed": 1, "failed": 0, "ignored": 0})
    if passed:
        outcome = "SELECTED_TEST_PASSED"
    elif compile_failure:
        outcome = "COMPILE_OR_LINK_FAILURE"
    elif actual_panic:
        outcome = "EXPECTED_PANIC_REPRODUCED" if expected_panic else "OTHER_TEST_PANIC"
    elif running == [0]:
        outcome = "ZERO_TESTS_EXECUTED"
    else:
        outcome = "INCONCLUSIVE_EXECUTION_OR_SELECTION"
    result = {
        "label": case["label"], "selector": case["selector"], "command": args,
        "returncode": returncode, "elapsed_seconds": round(time.monotonic() - started, 3),
        "outcome": outcome, "passed": passed, "running_test_counts": running,
        "test_summaries": summaries, "named_test_started": started_name, "named_failure": failed_name,
        "compile_or_link_failure": compile_failure, "actual_single_test_panic": actual_panic,
        "panic_locations": panics, "expected_panic_location": case["panic_location"],
        "expected_location_matches": location_matches, "expected_message_matches": message_matches,
        "expected_panic_reproduced": expected_panic,
    }
    # Print actual evidence before a mutation guard could stop the remaining cases.
    print("COMMAND_RESULT", json.dumps(result), flush=True)
    source_guard("after-" + case["label"])
    return result


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    require(os.environ.get("RUNNER_OS") == "Windows", "this diagnostic requires Windows")
    root = Path.cwd().resolve()
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = Path(os.environ["BASELINE_LOG_DIR"]).resolve()
    require(Path(__file__).resolve().is_relative_to(runner_temp)
            and not Path(__file__).resolve().is_relative_to(root), "harness must live in RUNNER_TEMP outside source")
    require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root),
            "logs must live in RUNNER_TEMP outside source")
    logs.mkdir(parents=True, exist_ok=True)
    report = {
        "source": SOURCE, "tree": TREE, "toolchain": TOOLCHAIN,
        "gate_definition": GATE_PIN, "fonts": FONTS_PIN, "runner_os": "Windows",
        "scope": "Only three selected tests on this fixed main; no complete main-suite claim.",
        "commands": [], "status": "FAILED", "final_source_guard_passed": False,
        "final_font_guard_passed": False,
    }
    fonts = None
    try:
        source_guard("checkout", full=False)
        fonts = prepare_fonts(root, runner_temp)
        source_guard("bootstrap-complete")
        rustc = subprocess.check_output(["rustc", "--version", "--verbose"], text=True, encoding="utf-8").strip()
        cargo = subprocess.check_output(["cargo", "--version"], text=True, encoding="utf-8").strip()
        require(rustc.splitlines()[0].startswith("rustc " + TOOLCHAIN + " "), "unexpected Rust toolchain")
        report.update(rustc=rustc, cargo=cargo)
        print("TOOLCHAIN", rustc, cargo, sep="\n", flush=True)
        for case in CASES:
            report["commands"].append(run_case(case, logs))
    except Exception as error:
        report["error"] = str(error)
        print("DIAGNOSTIC_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            source_guard("final")
            report["final_source_guard_passed"] = True
        except Exception as error:
            report["final_source_guard_error"] = str(error)
        try:
            require(fonts is not None, "font bootstrap did not complete")
            font_guard(fonts)
            report["final_font_guard_passed"] = True
        except Exception as error:
            report["final_font_guard_error"] = str(error)
        complete = len(report["commands"]) == len(CASES)
        passed = (complete and all(result["passed"] for result in report["commands"])
                  and report["final_source_guard_passed"] and report["final_font_guard_passed"]
                  and "error" not in report)
        report["status"] = "SELECTED_TESTS_PASSED" if passed else "FAILED"
        report["expected_panic_reproductions"] = sum(result["expected_panic_reproduced"] for result in report["commands"])
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("WINDOWS_MAIN_BASELINE_RESULT", json.dumps(report), flush=True)
        if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
            with Path(summary_path).open("a", encoding="utf-8") as summary_file:
                summary_file.write(f"## Selected Windows main tests: {report['status']}\n\n")
                summary_file.write(f"Source: {SOURCE}\n\nTree: {TREE}\n\n{report['scope']}\n\n")
                summary_file.write("| Test | Actual outcome | Expected panic matched |\n| --- | --- | --- |\n")
                for result in report["commands"]:
                    summary_file.write(f"| {result['label']} | {result['outcome']} | {result['expected_panic_reproduced']} |\n")
                summary_file.write("\nA matching expected failure still makes this job fail.\n")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
