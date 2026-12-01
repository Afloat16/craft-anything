#!/usr/bin/env python3
"""Exact-source lifecycle review checks, with compiled, bounded negative controls.

This file belongs only to the independent validation branch. It does not modify
feature tests or accept compilation failures, timeouts, ignored tests, or zero
tests as evidence that a production mutation was detected.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import signal
import subprocess
import sys
import threading
import time


CRATES = [
    "craft-anything-engine", "craft-anything-ai", "craft-anything-mcp",
    "craft-anything-ui-egui", "craft-anything-cli",
]
COMPILE_FAILURE = re.compile(
    r"error\[E\d+\]|error: could not compile|error: linking with|"
    r"error: failed to (?:run custom build command|load manifest|select a version)|"
    r"could not execute process|could not find `Cargo.toml`"
)
POSITIVE_RESULT = re.compile(r"test result: ok\. 1 passed; 0 failed; 0 ignored;")
NEGATIVE_RESULT = re.compile(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;")


class ValidationError(RuntimeError):
    pass


def emit(marker, **fields):
    print(marker + " " + json.dumps(fields, sort_keys=True), flush=True)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_manifest(path):
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if manifest.get("schema_version") != 1:
        raise ValidationError("Unsupported control manifest schema")
    cases = manifest.get("positives", [])
    controls = manifest.get("controls", [])
    if not cases or not controls:
        raise ValidationError("The manifest must contain positives and controls")
    ids = set()
    keys = set()
    for case in cases:
        identifier = case.get("id", "")
        if not re.fullmatch(r"[A-Za-z0-9_-]+", identifier) or identifier in ids:
            raise ValidationError(f"Invalid or duplicate positive ID: {identifier!r}")
        ids.add(identifier)
        target = case.get("target_args")
        if target != ["--lib"] and not (
            isinstance(target, list) and len(target) == 2
            and target[0] in ["--bin", "--test"]
            and re.fullmatch(r"[A-Za-z0-9_-]+", target[1] or "")
        ):
            raise ValidationError(f"Invalid target for {identifier}: {target!r}")
        selector = case.get("selector", "")
        if not re.fullmatch(r"[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)+", selector):
            raise ValidationError(f"An exact qualified selector is required: {identifier}")
        key = (case.get("crate"), tuple(target), selector)
        if case.get("crate") not in CRATES or key in keys:
            raise ValidationError(f"Unknown crate or duplicate positive: {identifier}")
        keys.add(key)
        platforms = case.get("platforms", [])
        if not platforms or set(platforms) - {"linux", "windows"}:
            raise ValidationError(f"Invalid platform list for {identifier}")
        if "windows" not in platforms and not case.get("windows_skip_reason"):
            raise ValidationError(f"Windows exclusion needs an explicit reason: {identifier}")
    control_ids = set()
    for control in controls:
        identifier = control.get("id", "")
        if not re.fullmatch(r"[A-Za-z0-9_-]+", identifier) or identifier in control_ids:
            raise ValidationError(f"Invalid or duplicate control ID: {identifier!r}")
        control_ids.add(identifier)
        if control.get("positive_id") not in ids or control.get("platforms") != ["linux"]:
            raise ValidationError(f"Control must name an existing positive and be Linux-only: {identifier}")
        failures = control.get("expected_failure_all", [])
        if not failures or not all(isinstance(item, str) and item for item in failures):
            raise ValidationError(f"Missing exact runtime-failure evidence: {identifier}")
        if not control.get("edits"):
            raise ValidationError(f"Control has no production mutation: {identifier}")
        for edit in control["edits"]:
            path = PurePosixPath(edit.get("file", ""))
            if path.is_absolute() or ".." in path.parts or path.suffix != ".rs" or "src" not in path.parts or "tests" in path.parts:
                raise ValidationError(f"Control may edit only a reviewed production Rust file: {path}")
            if not isinstance(edit.get("before"), str) or not edit["before"] or not isinstance(edit.get("after"), str):
                raise ValidationError(f"Invalid exact mutation: {identifier}")
            if edit["before"] == edit["after"]:
                raise ValidationError(f"Control does not change production logic: {identifier}")
    return manifest


def mutated_files(repo, control):
    """Prepare every edit in memory first; an absent/ambiguous anchor edits nothing."""
    contents = {}
    for edit in control["edits"]:
        relative = edit["file"]
        if relative not in contents:
            contents[relative] = (repo / relative).read_text(encoding="utf-8")
        before = edit["before"]
        occurrences = contents[relative].count(before)
        if occurrences != 1:
            raise ValidationError(f"{control['id']}: {relative} anchor matches {occurrences} times, expected 1")
        contents[relative] = contents[relative].replace(before, edit["after"], 1)
    return contents


def check_plan(repo, manifest):
    for control in manifest["controls"]:
        mutated_files(repo, control)
    emit("LIFECYCLE_PLAN_VALID", positives=len(manifest["positives"]), negatives=len(manifest["controls"]),
         windows_positives=sum("windows" in case["platforms"] for case in manifest["positives"]))


class Runner:
    def __init__(self, args, manifest):
        self.args = args
        self.repo = args.repo.resolve()
        self.logs = args.logs.resolve()
        self.logs.mkdir(parents=True, exist_ok=True)
        self.manifest = manifest
        self.results = []
        self.errors = []
        self.active = None
        self.metadata = {
            "source_sha": args.source_sha,
            "source_tree": args.source_tree,
            "validation_sha": os.environ.get("LIFECYCLE_VALIDATION_SHA"),
            "platform": args.mode,
            "manifest_sha256": digest(args.manifest),
            "runner_sha256": digest(Path(__file__)),
            "scope": "exact selected regressions; Windows source clippy; no full-suite or baseline-test claim",
        }
        (self.logs / "provenance.json").write_text(json.dumps(self.metadata, indent=2) + "\n", encoding="utf-8")

    def save_results(self):
        report = {"provenance": self.metadata, "results": self.results, "errors": self.errors}
        (self.logs / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    def git(self, *args):
        done = subprocess.run(["git", *args], cwd=self.repo, text=True, encoding="utf-8", errors="replace", capture_output=True, timeout=60)
        if done.returncode:
            raise ValidationError(f"git {' '.join(args)} failed: {done.stdout}{done.stderr}")
        return done.stdout.strip()

    def assert_source(self, phase):
        actual_sha = self.git("rev-parse", "HEAD")
        actual_tree = self.git("rev-parse", "HEAD^{tree}")
        index_tree = self.git("write-tree")
        if actual_sha != self.args.source_sha or actual_tree != self.args.source_tree or index_tree != self.args.source_tree:
            raise ValidationError(f"{phase}: source/index identity differs: HEAD={actual_sha}, tree={actual_tree}, index={index_tree}")
        self.git("diff", "--exit-code")
        self.git("diff", "--cached", "--exit-code", "HEAD")
        self.git("diff", "--exit-code", "HEAD")
        emit("LIFECYCLE_SOURCE_CLEAN", phase=phase, source_sha=actual_sha, source_tree=actual_tree, index_tree=index_tree)

    @staticmethod
    def kill_tree(process):
        if os.name == "nt":
            try:
                subprocess.run(["taskkill", "/PID", str(process.pid), "/T", "/F"], capture_output=True, timeout=15)
            except (OSError, subprocess.TimeoutExpired):
                pass
            if process.poll() is None:
                process.kill()
        else:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def command(self, name, command, seconds):
        path = self.logs / (name + ".log")
        timed_out = threading.Event()
        started = time.monotonic()
        print(f"::group::{name}", flush=True)
        emit("LIFECYCLE_COMMAND", name=name, argv=command, timeout_seconds=seconds, **self.metadata)
        lines = []
        process = None
        timer = None
        try:
            options = {"start_new_session": True} if os.name != "nt" else {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP}
            with path.open("w", encoding="utf-8", newline="\n") as output:
                output.write(json.dumps({"argv": command, "timeout_seconds": seconds, **self.metadata}) + "\n")
                output.flush()
                process = subprocess.Popen(command, cwd=self.repo, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                           text=True, encoding="utf-8", errors="replace", bufsize=1, **options)
                self.active = process

                def timeout():
                    timed_out.set()
                    self.kill_tree(process)

                timer = threading.Timer(seconds, timeout)
                timer.daemon = True
                timer.start()
                for line in process.stdout:
                    print(line, end="", flush=True)
                    output.write(line)
                    output.flush()
                    lines.append(line)
                status = process.wait(timeout=20)
                result = {"exit_code": status, "timed_out": timed_out.is_set(), "seconds": round(time.monotonic() - started, 3)}
                output.write("\nLIFECYCLE_PROCESS_RESULT " + json.dumps(result) + "\n")
            emit("LIFECYCLE_PROCESS_RESULT", name=name, **result)
            if timed_out.is_set():
                raise ValidationError(f"{name}: timed out after {seconds}s (a timeout is never an accepted negative)")
            return status, "".join(lines)
        finally:
            if timer is not None:
                timer.cancel()
            if process is not None and process.poll() is None:
                self.kill_tree(process)
                process.wait(timeout=20)
            self.active = None
            print("::endgroup::", flush=True)

    def test(self, case, phase):
        name = phase + "-" + case["id"]
        base = ["cargo", "test", "--locked", "-p", case["crate"], *case["target_args"]]
        # Compile separately with its own long budget. The subsequent exact cargo invocation
        # keeps Cargo's runtime environment (including Windows DLL search paths), while the
        # already-built test has a short independent deadline.
        status, output = self.command(name + "-compile", [*base, "--no-run"], self.args.compile_timeout)
        if status != 0 or COMPILE_FAILURE.search(output):
            raise ValidationError(f"{name}: test compilation failed (exit {status}); no runtime result is inferred")
        runtime = [*base, case["selector"], "--", "--exact", "--nocapture", "--test-threads=1"]
        return self.command(name, runtime, self.args.test_timeout)

    def positive(self, case, phase):
        status, output = self.test(case, phase)
        if status != 0 or COMPILE_FAILURE.search(output) or "running 1 test" not in output or case["selector"] not in output or not POSITIVE_RESULT.search(output):
            raise ValidationError(f"{case['id']}: {phase} did not execute and pass exactly the requested test (exit {status})")
        self.results.append({"phase": phase, "positive_id": case["id"], "selector": case["selector"], "result": "passed", "executed_tests": 1})
        self.save_results()

    def format_patch(self):
        """Diagnose a failed format check without validating an unpublished formatted tree."""
        self.assert_source("before-format-diagnostic")
        changed = []
        try:
            status, _ = self.command("format-diagnostic", ["cargo", "fmt", "--all"], self.args.compile_timeout)
            patch = subprocess.run(["git", "diff", "--binary", "HEAD"], cwd=self.repo, capture_output=True, timeout=60)
            if patch.returncode:
                raise ValidationError("Could not capture the formatting diagnostic diff")
            (self.logs / "format.patch").write_bytes(patch.stdout)
            if patch.stdout:
                print("FORMAT_PATCH_BASE64_BEGIN", flush=True)
                print(base64.b64encode(patch.stdout).decode("ascii"), flush=True)
                print("FORMAT_PATCH_BASE64_END", flush=True)
            else:
                emit("FORMAT_PATCH_EMPTY", formatter_exit_code=status)
            self.results.append({"phase": "format-diagnostic", "result": "diagnostic-only", "formatter_exit_code": status,
                                 "patch_bytes": len(patch.stdout), "patch_sha256": hashlib.sha256(patch.stdout).hexdigest(),
                                 "source_was_not_validated_after_formatting": True})
        finally:
            listing = subprocess.run(["git", "diff", "--name-only", "-z", "HEAD"], cwd=self.repo, capture_output=True, timeout=60)
            if listing.returncode:
                raise ValidationError("Could not enumerate formatting changes for source restoration")
            changed = [value.decode("utf-8") for value in listing.stdout.split(b"\0") if value]
            if changed:
                self.git("restore", "--source", self.args.source_sha, "--staged", "--worktree", "--", *changed)
            self.assert_source("after-format-diagnostic-restoration")
            self.save_results()

    def negative(self, control, case):
        self.assert_source("before-" + control["id"])
        files = mutated_files(self.repo, control)
        try:
            for relative, contents in files.items():
                (self.repo / relative).write_text(contents, encoding="utf-8", newline="\n")
            diff = self.git("diff", "--", *files)
            (self.logs / (control["id"] + ".patch")).write_text(diff + "\n", encoding="utf-8")
            emit("LIFECYCLE_MUTATION", control=control["id"], files=list(files), selector=case["selector"])
            status, output = self.test(case, "negative-" + control["id"])
            named_failure = re.search(r"(?m)^\s+" + re.escape(case["selector"]) + r"\s*$", output)
            selected_panic = re.search(r"thread ['\"]" + re.escape(case["selector"]) + r"['\"](?: \([^)]*\))? panicked at", output)
            if (status != 101 or COMPILE_FAILURE.search(output) or "running 1 test" not in output
                    or not NEGATIVE_RESULT.search(output) or not named_failure or not selected_panic
                    or not all(message in output for message in control["expected_failure_all"])):
                raise ValidationError(f"{control['id']}: old production logic did not produce the requested runtime assertion failure (exit {status})")
            self.results.append({"phase": "negative", "control_id": control["id"], "positive_id": case["id"],
                                 "result": "expected-runtime-assertion", "exit_code": status,
                                 "matched_messages": control["expected_failure_all"]})
            emit("LIFECYCLE_NEGATIVE_ASSERTION_CONFIRMED", control=control["id"], selector=case["selector"], exit_code=status)
        finally:
            # Restore only the exact reviewed mutation files from the pinned source. Any
            # unexpected change elsewhere remains visible and fails the full source guard.
            self.git("restore", "--source", self.args.source_sha, "--staged", "--worktree", "--", *files)
            self.assert_source("restored-" + control["id"])
            self.save_results()

    def source_gates(self):
        checks = [("rustfmt", ["cargo", "fmt", "--all", "--check"])] if self.args.rustfmt_only else [
            ("fmt", ["cargo", "xtask", "fmt", "--check"]), ("schemas", ["cargo", "xtask", "schemas", "--check"]),
        ]
        for label, command in checks:
            status, _ = self.command(label, command, self.args.compile_timeout)
            if status:
                self.results.append({"phase": "source-gate", "name": label, "result": "failed", "exit_code": status})
                if label in ("fmt", "rustfmt"):
                    try:
                        self.format_patch()
                    except Exception as error:
                        self.errors.append(f"Formatting diagnostic: {error}")
                raise ValidationError(f"{label} failed (exit {status})")
            self.results.append({"phase": "source-gate", "name": label, "result": "passed"})

    def run(self):
        self.assert_source("start")
        check_plan(self.repo, self.manifest)
        if self.args.source_only:
            if self.args.mode != "linux":
                raise ValidationError("Source-only gates run on Linux")
            self.source_gates()
            self.assert_source("after-source-gates")
            self.save_results()
            emit("LIFECYCLE_SOURCE_GATES_PASSED", source_sha=self.args.source_sha, source_tree=self.args.source_tree)
            return
        selected = []
        for case in self.manifest["positives"]:
            if self.args.mode not in case["platforms"]:
                reason = case.get("windows_skip_reason", "test is unavailable on this platform")
                self.results.append({"phase": "positive", "positive_id": case["id"], "result": "not-run-platform", "reason": reason})
                emit("LIFECYCLE_UNIX_ONLY_NOT_RUN", positive_id=case["id"], reason=reason)
            else:
                selected.append(case)
        # The separate source-gates job checks this same immutable source/tree. Focused
        # legs do not repeat its cold xtask compilation; every leg still verifies its own
        # exact source and index before, between and after tests and controls.
        positive_errors = []
        for case in selected:
            try:
                self.positive(case, "positive")
            except Exception as error:
                self.errors.append(str(error))
                positive_errors.append(str(error))
                emit("LIFECYCLE_POSITIVE_FAILED", positive_id=case["id"], error=str(error))
                if self.args.mode == "linux":
                    break
        self.assert_source("after-initial-positives")
        if not positive_errors:
            emit("LIFECYCLE_ALL_POSITIVES_PASSED", unique_tests=len(selected), platform=self.args.mode, **{
                "source_sha": self.args.source_sha, "source_tree": self.args.source_tree,
            })
            (self.logs / "all-positives-passed.json").write_text(json.dumps({"unique_tests": len(selected), **self.metadata}, indent=2) + "\n", encoding="utf-8")
        if self.args.mode == "linux" and not positive_errors:
            cases = {case["id"]: case for case in selected}
            for control in self.manifest["controls"]:
                case = cases[control["positive_id"]]
                try:
                    self.negative(control, case)
                except Exception as error:
                    self.errors.append(str(error))
                    emit("LIFECYCLE_CONTROL_FAILED", control=control["id"], error=str(error))
                # This source check must pass even after a rejected/failed control. Do not
                # continue with a dirty source or let a mutant reach a later case.
                self.assert_source("before-restore-positive-" + control["id"])
                try:
                    self.positive(case, "restore-positive-" + control["id"])
                except Exception as error:
                    self.errors.append(str(error))
                    emit("LIFECYCLE_RESTORED_POSITIVE_FAILED", control=control["id"], error=str(error))
        if self.args.mode == "windows":
            # Keep Clippy evidence even if an independent positive failed, while preserving
            # the nonzero final gate result. No known main failures are executed or excluded.
            command = ["cargo", "clippy", "--locked"]
            for crate in CRATES:
                command.extend(["-p", crate])
            command.extend(["--all-targets", "--", "-D", "warnings"])
            try:
                status, _ = self.command("windows-five-crate-clippy", command, self.args.compile_timeout)
                if status:
                    raise ValidationError(f"Windows five-crate Clippy failed (exit {status})")
                self.results.append({"phase": "source-gate", "name": "windows-five-crate-all-target-clippy", "result": "passed"})
            except Exception as error:
                self.errors.append(str(error))
                emit("LIFECYCLE_CLIPPY_FAILED", error=str(error))
        self.assert_source("finish")
        self.save_results()
        if not self.errors:
            emit("LIFECYCLE_VALIDATION_PASSED", platform=self.args.mode, unique_initial_positives=len(selected),
                 negative_controls=len(self.manifest["controls"]) if self.args.mode == "linux" else 0,
                 restored_positive_invocations=len(self.manifest["controls"]) if self.args.mode == "linux" else 0,
                 source_sha=self.args.source_sha, source_tree=self.args.source_tree)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument("--logs", type=Path, default=Path.cwd() / "lifecycle-review-logs")
    parser.add_argument("--mode", choices=["linux", "windows"], default="linux")
    parser.add_argument("--source-sha", default=os.environ.get("LIFECYCLE_SOURCE_SHA", ""))
    parser.add_argument("--source-tree", default=os.environ.get("LIFECYCLE_SOURCE_TREE", ""))
    parser.add_argument("--compile-timeout", type=int, default=1800)
    parser.add_argument("--test-timeout", type=int, default=180)
    parser.add_argument("--check-plan", action="store_true")
    parser.add_argument("--source-only", action="store_true")
    parser.add_argument("--rustfmt-only", action="store_true")
    args = parser.parse_args()
    if args.rustfmt_only and not args.source_only:
        parser.error("--rustfmt-only requires --source-only")
    manifest = load_manifest(args.manifest)
    if args.check_plan:
        check_plan(args.repo.resolve(), manifest)
        return 0
    if not all(re.fullmatch(r"[0-9a-f]{40}", value) for value in [args.source_sha, args.source_tree]):
        raise ValidationError("Pin a complete source commit SHA and tree SHA before running")
    if (os.name == "nt") != (args.mode == "windows"):
        raise ValidationError("The requested platform does not match the actual runner")
    os.environ["CARGO_TERM_COLOR"] = "never"
    os.environ["RUST_BACKTRACE"] = "0"
    runner = Runner(args, manifest)

    def interrupted(signum, _frame):
        raise ValidationError(f"Validation interrupted by signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        runner.run()
    except BaseException as error:
        runner.errors.append(f"{type(error).__name__}: {error}")
        emit("LIFECYCLE_VALIDATION_ERROR", error=str(error))
    finally:
        if runner.active is not None:
            runner.kill_tree(runner.active)
        try:
            runner.assert_source("final-unconditional-check")
        except Exception as error:
            runner.errors.append(f"Final source verification: {error}")
        runner.save_results()
        # The complete report is also in the workflow log: the reused gate uploads artifacts
        # only on successful steps, so a failed gate must not be masked just to upload files.
        emit("LIFECYCLE_FINAL_REPORT", provenance=runner.metadata, results=runner.results, errors=runner.errors)
    return 1 if runner.errors else 0


if __name__ == "__main__":
    sys.exit(main())
