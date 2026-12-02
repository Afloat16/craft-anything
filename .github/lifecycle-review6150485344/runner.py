"""Validate one immutable source checkout; this harness is not part of that tree."""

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


TOOLCHAIN = "1.100.1"
FONTS_PIN = "b076417b5880bd4154bd22f00695b1d28c6bea83"
GATE_PIN = "b2726eb1defb6eccdfad920cc6988e1e3ec1c3c9"
ENGINE = "craft-anything-engine"
AI = "craft-anything-ai"
UI = "craft-anything-ui-egui"
TEST_SUMMARY = re.compile(r"test result: ok\. ([1-9]\d*) passed;")


def capture(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, text=True, encoding="utf-8").strip()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(*args, cwd=None):
    return capture("git", *args, cwd=cwd)


def source_guard(source, tree, phase, full=True):
    require(git("rev-parse", "HEAD") == source, phase + ": unexpected HEAD")
    require(git("rev-parse", "HEAD^{tree}") == tree, phase + ": unexpected source tree")
    require(git("write-tree") == tree, phase + ": index differs from source tree")
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    subprocess.run(["git", "diff", "--cached", "--exit-code", "--no-ext-diff"], check=True)
    if full:
        untracked = git("ls-files", "--others", "--exclude-standard")
        require(not untracked, phase + ": nonignored untracked source files: " + untracked)
    print("SOURCE_CHECK", phase, source, tree, "clean" if full else "tracked clean", flush=True)


def prepare_fonts(root, runner_temp):
    # gate-setup checks out the public pinned asset repository inside the source
    # root. Verify that checkout, then move it out before the source secret scan.
    fonts = root / "craft-fonts"
    require(fonts.is_dir() and not fonts.is_symlink(), "pinned craft-fonts checkout missing")
    require(Path(git("rev-parse", "--show-toplevel", cwd=fonts)).resolve() == fonts.resolve(), "craft-fonts is not its own checkout")
    require(git("rev-parse", "HEAD", cwd=fonts) == FONTS_PIN, "unexpected craft-fonts commit")
    require(not git("status", "--porcelain", "--untracked-files=all", cwd=fonts), "craft-fonts checkout is not clean")
    require(os.environ.get("CRAFT_FONTS_REQUIRED") == "1", "required-font build guard is absent")
    selected = Path(os.environ["CRAFT_FONTS_DIR"]).resolve()
    suffix = selected.relative_to(fonts.resolve())
    destination = Path(tempfile.mkdtemp(prefix="lifecycle-fonts-", dir=runner_temp)) / "craft-fonts"
    shutil.move(str(fonts), str(destination))
    os.environ["CRAFT_FONTS_DIR"] = str(destination / suffix)
    require(git("rev-parse", "HEAD", cwd=destination) == FONTS_PIN, "moved craft-fonts commit changed")
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
    print("PINNED_FONTS", FONTS_PIN, "verified and moved to RUNNER_TEMP", flush=True)


def command_plan(mode):
    return [
        ("format", ["cargo", "xtask", "fmt", "--check"], False),
        ("cli-build", ["cargo", "build", "--locked", "-p", "craft-anything-cli"], False),
        ("ai-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", AI], True),
        ("ui-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", UI], True),
        ("ai-ui-clippy", ["cargo", "clippy", "--locked", "-p", AI, "-p", UI, "--all-targets", "--", "-D", "warnings"], False),
        ("status", ["cargo", "xtask", "status"], False),
        ("layers", ["cargo", "xtask", "layers"], False),
        ("locks", ["cargo", "xtask", "locks"], False),
        ("i18n-coverage", ["cargo", "xtask", "i18n-coverage"], False),
        ("secrets", ["cargo", "xtask", "secrets"], False),
        ("tools", ["cargo", "xtask", "tools", "--check"], False),
        ("schemas", ["cargo", "xtask", "schemas", "--check"], False),
    ]


def run_command(label, args, needs_tests, logs, source, tree):
    source_guard(source, tree, "before-" + label)
    print("RUN", label, " ".join(args), flush=True)
    started = time.monotonic()
    passing_summaries = []
    with (logs / (label + ".log")).open("w", encoding="utf-8") as log:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", bufsize=1)
        require(process.stdout is not None, label + ": missing output pipe")
        for line in process.stdout:
            log.write(line)
            log.flush()
            # Keep complete failed-command evidence in the native Actions log as
            # well as RUNNER_TEMP. Shared gate uploads artifacts only on success.
            print(line, end="", flush=True)
            if TEST_SUMMARY.search(line):
                passing_summaries.append(line.strip())
        returncode = process.wait()
    source_guard(source, tree, "after-" + label)
    passed = returncode == 0 and (not needs_tests or bool(passing_summaries))
    result = {
        "label": label,
        "command": args,
        "returncode": returncode,
        "passed": passed,
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "passing_test_summaries": passing_summaries,
    }
    if needs_tests and not passing_summaries:
        result["test_evidence_error"] = "No nonzero passing Rust test summary was observed."
    print("COMMAND_RESULT", json.dumps(result), flush=True)
    return result


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    require(len(sys.argv) == 2 and sys.argv[1] in ("linux", "windows", "macos"), "expected linux, windows or macos mode")
    mode = sys.argv[1]
    require(os.environ.get("RUNNER_OS") == {"linux": "Linux", "windows": "Windows", "macos": "macOS"}[mode], "runner OS does not match requested mode")
    source = os.environ["LIFECYCLE_SOURCE_SHA"]
    tree = os.environ["LIFECYCLE_SOURCE_TREE"]
    require(re.fullmatch(r"[0-9a-f]{40}", source) is not None, "SOURCE_SHA must be a complete commit SHA, not a placeholder")
    require(re.fullmatch(r"[0-9a-f]{40}", tree) is not None, "SOURCE_TREE must be a complete tree SHA, not a placeholder")
    root = Path.cwd().resolve()
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = Path(os.environ["LIFECYCLE_LOG_DIR"]).resolve()
    harness = Path(__file__).resolve()
    require(harness.is_relative_to(runner_temp) and not harness.is_relative_to(root), "harness must be outside source, in RUNNER_TEMP")
    require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root), "logs must be outside source, in RUNNER_TEMP")
    logs.mkdir(parents=True, exist_ok=True)
    report = {"mode": mode, "runner_os": os.environ.get("RUNNER_OS"), "architecture": platform.machine(), "source": source, "tree": tree, "gate_definition": GATE_PIN, "fonts": FONTS_PIN, "commands": [], "status": "FAIL"}
    final_guard = False
    try:
        source_guard(source, tree, "checkout", full=False)
        prepare_fonts(root, runner_temp)
        source_guard(source, tree, "bootstrap-complete")
        rustc = capture("rustc", "--version", "--verbose")
        cargo = capture("cargo", "--version")
        require(rustc.splitlines()[0].startswith("rustc " + TOOLCHAIN + " "), "unexpected Rust toolchain: " + rustc.splitlines()[0])
        report["rustc"] = rustc
        report["cargo"] = cargo
        print("TOOLCHAIN", rustc, cargo, sep="\n", flush=True)
        for label, args, needs_tests in command_plan(mode):
            # A test failure is retained while independent remaining checks run.
            # Any source/index mutation stops the run immediately in the guard.
            report["commands"].append(run_command(label, args, needs_tests, logs, source, tree))
        positive_tests = {result["label"]: result["passed"] for result in report["commands"]}
        # A lint failure must remain red without hiding independent behavioral
        # evidence. Negative controls require both unchanged positive test suites.
        if mode == "linux" and all(positive_tests.get(label, False) for label in ("ai-full-crate", "ui-full-crate")):
            negative = Path(os.environ["LIFECYCLE_NEGATIVE_SCRIPT"]).resolve()
            require(negative.is_relative_to(runner_temp) and not negative.is_relative_to(root), "negative harness must be outside source")
            report["commands"].append(run_command("scoped-negative-controls", [sys.executable, str(negative)], False, logs, source, tree))
        if all(result["passed"] for result in report["commands"]):
            report["status"] = "PASS"
    except Exception as error:
        report["error"] = str(error)
        print("VALIDATION_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            source_guard(source, tree, "final")
            final_guard = True
        except Exception as error:
            report["status"] = "FAIL"
            report["final_guard_error"] = str(error)
            print("FINAL_SOURCE_ERROR", str(error), flush=True)
        report["final_source_guard_passed"] = final_guard
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("VALIDATION_SUMMARY", json.dumps(report), flush=True)
        if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
            with Path(summary_path).open("a", encoding="utf-8") as summary:
                summary.write(f"## Current-source {mode} validation: {report['status']}\n\n")
                summary.write(f"Source: `{source}`  \nTree: `{tree}`  \nRust: `{TOOLCHAIN}`\n\n")
                summary.write("| Check | Result |\n| --- | --- |\n")
                for result in report["commands"]:
                    summary.write(f"| {result['label']} | {'PASS' if result['passed'] else 'FAIL'} |\n")
                summary.write(f"\nFinal source/tree/index/clean guard: {'PASS' if final_guard else 'FAIL'}.\n")
                if "error" in report:
                    summary.write("\nThe plan did not finish; see VALIDATION_ERROR in the Actions log.\n")
    if report["status"] == "PASS" and final_guard:
        print("VALIDATION_COMPLETE", mode, source, tree, flush=True)
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())

