"""Run an unchanged main test on native macOS and preserve its actual exit status."""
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
TEST_BLOB = "22b27de69baebb0b09854a6c3d07d0d407377477"
TEST_PATH = "crates/ui-egui/src/game_files.rs"
TEST = "game_files::tests::a_non_text_folder_is_refused_before_a_look_starts"
TOOLCHAIN = "1.100.1"
FONTS_PIN = "b076417b5880bd4154bd22f00695b1d28c6bea83"
GATE_PIN = "b2726eb1defb6eccdfad920cc6988e1e3ec1c3c9"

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
    destination = Path(tempfile.mkdtemp(prefix="main-baseline-fonts-", dir=runner_temp)) / "craft-fonts"
    shutil.move(str(fonts), str(destination))
    os.environ["CRAFT_FONTS_DIR"] = str(destination / suffix)
    require(git("rev-parse", "HEAD", cwd=destination) == FONTS_PIN, "moved craft-fonts commit changed")
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
    print("PINNED_FONTS", FONTS_PIN, "verified and moved to RUNNER_TEMP", flush=True)



def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    root = Path.cwd().resolve()
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = runner_temp / "main-nontext-baseline-logs"
    logs.mkdir(parents=True, exist_ok=True)
    harness = Path(__file__).resolve()
    report = {
        "source": SOURCE, "tree": TREE, "test_file_blob": TEST_BLOB,
        "test": TEST, "gate_definition": GATE_PIN, "fonts": FONTS_PIN,
        "runner_os": os.environ.get("RUNNER_OS"), "architecture": platform.machine(),
        "status": "FAIL", "test_returncode": None, "test_summary": [],
    }
    exit_code = 2
    final_guard = False
    try:
        require(os.environ.get("RUNNER_OS") == "macOS", "native macOS runner required")
        require(harness.is_relative_to(runner_temp) and not harness.is_relative_to(root), "harness must remain outside source")
        require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root), "logs must remain outside source")
        source_guard(SOURCE, TREE, "checkout", full=False)
        require(git("rev-parse", "HEAD:" + TEST_PATH) == TEST_BLOB, "main test file differs from the recorded blob")
        prepare_fonts(root, runner_temp)
        source_guard(SOURCE, TREE, "before-exact-main-test")
        rustc = capture("rustc", "--version", "--verbose")
        cargo = capture("cargo", "--version")
        require(rustc.splitlines()[0].startswith("rustc " + TOOLCHAIN + " "), "unexpected Rust version")
        report["rustc"] = rustc
        report["cargo"] = cargo
        print("TOOLCHAIN", rustc, cargo, sep="\n", flush=True)
        command = ["cargo", "test", "--locked", "-p", "craft-anything-ui-egui", "--lib", TEST,
                   "--", "--exact", "--nocapture", "--test-threads=1"]
        report["command"] = command
        print("EXACT_MAIN_TEST", json.dumps(command), flush=True)
        started = time.monotonic()
        output = []
        with (logs / "exact-main-test.log").open("w", encoding="utf-8") as log:
            process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                       text=True, encoding="utf-8", errors="replace", bufsize=1)
            require(process.stdout is not None, "test output pipe missing")
            for line in process.stdout:
                output.append(line)
                log.write(line)
                log.flush()
                print(line, end="", flush=True)
            exit_code = process.wait()
        report["test_returncode"] = exit_code
        report["elapsed_seconds"] = round(time.monotonic() - started, 2)
        report["test_summary"] = [line.strip() for line in output if "test result:" in line]
        report["one_test_executed"] = any(re.search(r"\brunning 1 test\b", line) for line in output)
        source_guard(SOURCE, TREE, "after-exact-main-test")
        if exit_code == 0:
            require(report["one_test_executed"] and any("test result: ok. 1 passed;" in line for line in output),
                    "the exact test did not execute successfully")
            report["status"] = "PASS"
        # A real test failure is a failed job, including the known baseline failure.
        # No expected-failure override or continue-on-error is used.
    except Exception as error:
        exit_code = 2
        report["error"] = str(error)
        print("BASELINE_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            source_guard(SOURCE, TREE, "final")
            final_guard = True
        except Exception as error:
            exit_code = 2
            report["status"] = "FAIL"
            report["final_guard_error"] = str(error)
            print("FINAL_SOURCE_ERROR", str(error), flush=True)
        report["final_source_guard_passed"] = final_guard
        report["job_exit_code"] = exit_code
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("EXACT_MAIN_BASELINE_SUMMARY", json.dumps(report), flush=True)
        if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
            with Path(summary_path).open("a", encoding="utf-8") as summary:
                summary.write(f"## Exact main macOS test: {report['status']}\n\n")
                summary.write(f"Source: `{SOURCE}`  \nTree: `{TREE}`  \nTest file blob: `{TEST_BLOB}`\n\n")
                summary.write(f"Test: `{TEST}`  \nCargo exit: `{report['test_returncode']}`  \nFinal source guard: `{final_guard}`\n\n")
                for line in report["test_summary"]:
                    summary.write(line + "\n")
    return exit_code

if __name__ == "__main__":
    sys.exit(main())
