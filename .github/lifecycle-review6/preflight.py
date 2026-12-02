"""Check one immutable R6 source and prove scoped behavioral regressions.

This file and its control plan run from RUNNER_TEMP on a validation-only branch.
They are never part of the pull request's source tree.
"""

from pathlib import Path
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time


AI = "craft-anything-ai"
CLI = "craft-anything-cli"
COUNTS = re.compile(r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def module(path):
    spec = importlib.util.spec_from_file_location("native_guard", path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


def stream_command(command, path, environment, cwd=None):
    began = time.monotonic()
    with path.open("w", encoding="utf-8") as output:
        child = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                 text=True, encoding="utf-8", errors="replace", env=environment, cwd=cwd)
        require(child.stdout is not None, "missing command output")
        for line in child.stdout:
            output.write(line)
            output.flush()
            print(line, end="", flush=True)
        code = child.wait()
    raw = path.read_bytes()
    return {"command": command, "cwd": str(Path(cwd or Path.cwd()).resolve()), "exit_code": code,
            "seconds": round(time.monotonic() - began, 2), "log": str(path),
            "log_sha256": digest(raw)}, raw.decode("utf-8", errors="replace")


def isolated_environment(logs, label):
    environment = os.environ.copy()
    temporary = Path(tempfile.mkdtemp(prefix=label + "-", dir=logs))
    environment["TMPDIR"] = str(temporary)
    environment["TMP"] = str(temporary)
    environment["TEMP"] = str(temporary)
    return environment


def source_diff():
    return subprocess.check_output(["git", "diff", "--binary", "HEAD"])


def exact_guard(source, tree, expected_diff, expected_files):
    for command, expected in [(["git", "rev-parse", "HEAD"], source),
                              (["git", "rev-parse", "HEAD^{tree}"], tree),
                              (["git", "write-tree"], tree)]:
        require(subprocess.check_output(command, text=True).strip() == expected,
                "Control changed source HEAD, tree, or index")
    require(digest(source_diff()) == expected_diff, "Unexpected controlled source diff")
    require(not subprocess.check_output(["git", "ls-files", "--others", "--exclude-standard"]).strip(),
            "Nonignored untracked file appeared in the source tree")
    for name, expected in expected_files.items():
        require(digest(Path(name).read_bytes()) == expected, "Controlled file changed: " + name)


def atomic_write(path, data):
    descriptor, temporary = tempfile.mkstemp(prefix=".r6-control-", dir=path.parent)
    temporary = Path(temporary)
    try:
        with os.fdopen(descriptor, "wb") as output:
            os.chmod(temporary, path.stat().st_mode & 0o777)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def build_binary(group, logs, environment):
    package, target = group["package"], group["target"]
    require(package in (AI, CLI), "Control package outside the reviewed scope")
    if target == "lib":
        require(package == AI, "Only the AI library control binary is expected")
        selector = ["--lib"]
        target_name = "craft_anything_ai"
        kind = "lib"
    else:
        require(package == CLI and target == "test:cli", "Unknown integration control binary")
        selector = ["--test", "cli"]
        target_name = "cli"
        kind = "test"
    command = ["cargo", "test", "--locked", "-p", package, *selector,
               "--no-run", "--message-format=json"]
    record, output = stream_command(command, logs / (group["name"] + "-compile.log"), environment)
    completed, binaries, cli_programs = [], [], []
    for line in output.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("reason") == "build-finished":
            completed.append(event.get("success"))
        if (event.get("reason") == "compiler-artifact" and event.get("executable")
                and event.get("profile", {}).get("test")
                and event.get("target", {}).get("name") == target_name
                and kind in event.get("target", {}).get("kind", [])):
            binaries.append(event["executable"])
        if (package == CLI and event.get("reason") == "compiler-artifact" and event.get("executable")
                and not event.get("profile", {}).get("test")
                and event.get("target", {}).get("name") == CLI
                and "bin" in event.get("target", {}).get("kind", [])):
            cli_programs.append(event["executable"])
    record.update(stage="control-compile", group=group["name"], build_finished=completed)
    require(record["exit_code"] == 0 and completed == [True] and len(set(binaries)) == 1,
            "Control build failed or did not produce exactly the intended binary; no regression evidence")
    binary = Path(binaries[0]).resolve()
    require(binary.is_file(), "Control binary is missing")
    record["binary_sha256"] = digest(binary.read_bytes())
    if package == CLI:
        require(len(set(cli_programs)) == 1, "Controlled CLI build did not identify its real program binary")
        program = Path(cli_programs[0]).resolve()
        require(program.is_file(), "The controlled CLI program binary is missing")
        record["cli_program"] = {"path": str(program), "sha256": digest(program.read_bytes())}
    return binary, record


def controls(plan, source, tree, logs, report, save):
    require(plan["source_sha"] == source and plan["source_tree"] == tree,
            "Control plan is for another candidate")
    candidate = {name: Path(name).read_bytes() for name in plan["files"]}
    require(candidate, "Empty control plan")
    for name, raw in candidate.items():
        require(digest(raw) == plan["files"][name], "Control candidate bytes changed: " + name)
    changed = dict(candidate)
    mutations = plan["mutations"]
    require(mutations and len({item["name"] for item in mutations}) == len(mutations),
            "Missing or duplicate control mutations")
    for mutation in mutations:
        name = mutation["path"]
        require(name in changed, "Mutation outside the planned source files")
        before, after = mutation["before"].encode(), mutation["after"].encode()
        require(before != after and changed[name].count(before) == 1,
                "Control mutation anchor is missing or ambiguous: " + mutation["name"])
        changed[name] = changed[name].replace(before, after, 1)
    report["control_plan_sha256"] = digest(json.dumps(plan, sort_keys=True).encode())
    report["control_files"] = {name: {"candidate_sha256": digest(candidate[name]),
                                      "controlled_sha256": digest(changed[name])} for name in candidate}
    attempted = set()
    restored = False
    try:
        for name, raw in changed.items():
            attempted.add(name)
            atomic_write(Path(name), raw)
        fingerprint = digest(source_diff())
        expected = {name: digest(raw) for name, raw in changed.items()}
        report["controlled_diff_sha256"] = fingerprint
        exact_guard(source, tree, fingerprint, expected)
        save()
        targets = set()
        for group in plan["groups"]:
            exact_guard(source, tree, fingerprint, expected)
            environment = isolated_environment(logs, "control-" + group["name"])
            binary, compiled = build_binary(group, logs, environment)
            report["controls"].append(compiled)
            save()
            for item in group["tests"]:
                test = item["test"]
                require(test not in targets, "Duplicate control target: " + test)
                targets.add(test)
                negative = item["expected"] == "fail"
                require(negative or item["expected"] == "pass", "Unknown expected result")
                exact_guard(source, tree, fingerprint, expected)
                require(digest(binary.read_bytes()) == compiled["binary_sha256"], "Control binary changed")
                if program := compiled.get("cli_program"):
                    require(digest(Path(program["path"]).read_bytes()) == program["sha256"], "Controlled CLI program binary changed")
                command = [str(binary), test, "--exact", "--test-threads=1"]
                # Cargo normally runs each package's tests from that package directory.
                package_directory = Path("crates/ai" if group["package"] == AI else "apps/craft-anything-cli").resolve()
                record, output = stream_command(command, logs / (group["name"] + "-" + test.replace("::", "-") + ".log"),
                                                environment, cwd=package_directory)
                counts = [list(result) for result in COUNTS.findall(output)]
                wanted = [["FAILED", "0", "1", "0"]] if negative else [["ok", "1", "0", "0"]]
                passed = record["exit_code"] == (101 if negative else 0) and counts == wanted
                panic = re.search(r"^thread '([^']+)'[^\n]* panicked at[^\n]*\n(?:.*\n){0,10}", output, re.MULTILINE)
                if negative:
                    passed = (passed and panic is not None and panic.group(1) == test
                              and item["expected_panic_fragment"] in panic.group(0)
                              and re.findall(r"^test (\S+) \.\.\. FAILED\s*$", output, re.MULTILINE) == [test]
                              and "could not compile" not in output and "error[E" not in output)
                else:
                    passed = passed and "panicked at" not in output
                record.update(stage="negative" if negative else "positive-control", test=test,
                              expected=item["expected"], counts=counts, verified=bool(passed))
                if panic:
                    record["observed_panic"] = panic.group(0)
                if negative:
                    record["expected_cause"] = item["expected_cause"]
                    record["expected_panic_fragment"] = item["expected_panic_fragment"]
                report["controls"].append(record)
                print("CONTROL_RESULT", json.dumps(record), flush=True)
                save()
                require(passed, "Unexpected control outcome or wrong failure cause: " + test)
            exact_guard(source, tree, fingerprint, expected)
        report["all_expected_controls"] = True
    finally:
        # Refuse to overwrite an unexpected source change, even during recovery.
        for name, raw in candidate.items():
            require(digest(Path(name).read_bytes()) in {digest(raw), digest(changed[name])},
                    "Unexpected file change; refusing control restoration: " + name)
        for name in attempted:
            atomic_write(Path(name), candidate[name])
        restored = all(Path(name).read_bytes() == raw for name, raw in candidate.items()) and not source_diff()
        report["controls_restored_byte_exact"] = bool(restored)
        save()
        require(restored, "Candidate source was not restored byte-for-byte")
        print("CONTROL_RESTORATION", source, tree, "byte-exact", flush=True)


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    here = Path(__file__).resolve().parent
    native = module(here / "native_runner.py")
    source, tree = os.environ["LIFECYCLE_SOURCE_SHA"], os.environ["LIFECYCLE_SOURCE_TREE"]
    require(all(re.fullmatch(r"[a-f0-9]{40}", value) for value in (source, tree)), "Exact source identifiers required")
    require(os.environ.get("RUNNER_OS") == "Linux", "Preflight controls require the intended Linux runner")
    root, runner_temp = Path.cwd().resolve(), Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = Path(os.environ["LIFECYCLE_LOG_DIR"]).resolve()
    require(here.is_relative_to(runner_temp) and not here.is_relative_to(root), "Harness must be outside source")
    require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root), "Logs must be outside source")
    logs.mkdir(parents=True, exist_ok=False)
    report = {"source": source, "tree": tree, "status": "FAIL", "commands": [], "controls": [],
              "scope": "Full changed AI/CLI crates, strict lint, applicable repository gates, and scoped behavioral controls."}

    def save():
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    commands = [
        ("format", ["cargo", "xtask", "fmt", "--check"], False),
        ("cli-build", ["cargo", "build", "--locked", "-p", CLI], False),
        ("ai-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", AI], True),
        ("cli-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", CLI], True),
        ("ai-cli-strict-clippy", ["cargo", "clippy", "--locked", "-p", AI, "-p", CLI,
                                  "--all-targets", "--", "-D", "warnings"], False),
        *[(name, ["cargo", "xtask", name], False) for name in ("status", "layers", "locks", "i18n-coverage", "secrets")],
        *[(name, ["cargo", "xtask", name, "--check"], False) for name in ("tools", "schemas")],
    ]
    try:
        native.source_guard(source, tree, "preflight-checkout", full=False)
        native.prepare_fonts(root, runner_temp)
        native.source_guard(source, tree, "preflight-bootstrap")
        rustc = native.capture("rustc", "--version", "--verbose")
        require(rustc.splitlines()[0].startswith("rustc " + native.TOOLCHAIN + " "), "Wrong Rust toolchain")
        report["rustc"] = rustc
        print("PREFLIGHT_TOOLCHAIN", rustc, flush=True)
        for label, command, needs_tests in commands:
            native.source_guard(source, tree, "before-" + label)
            record, output = stream_command(command, logs / (label + ".log"), isolated_environment(logs, label))
            native.source_guard(source, tree, "after-" + label)
            counts = [list(result) for result in COUNTS.findall(output)]
            passed = record["exit_code"] == 0 and (not needs_tests or counts and any(int(item[1]) > 0 for item in counts)
                                                       and all(item[0] == "ok" and item[2] == "0" for item in counts))
            record.update(label=label, passed=bool(passed), counts=counts)
            report["commands"].append(record)
            print("PREFLIGHT_COMMAND_RESULT", json.dumps(record), flush=True)
            save()
            require(passed, "Candidate command failed: " + label)
        report["all_candidate_commands_passed"] = True
        controls(json.loads((here / "controls.json").read_text()), source, tree, logs, report, save)
        native.source_guard(source, tree, "preflight-controls-restored")
        report["status"] = "PASS"
    except Exception as error:
        report["error"] = str(error)
        print("PREFLIGHT_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            native.source_guard(source, tree, "preflight-final")
            report["final_source_guard_passed"] = True
        except Exception as error:
            report["status"] = "FAIL"
            report["final_source_guard_error"] = str(error)
        save()
        print("PREFLIGHT_SUMMARY", json.dumps(report), flush=True)
    if report["status"] == "PASS":
        print("PREFLIGHT_COMPLETE", source, tree, flush=True)
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
