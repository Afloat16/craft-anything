"""Run exact production-only negative controls on one immutable Linux checkout.

Usage: python negative-v3.py --cases cases.json [--source SHA --tree TREE]
Source/tree default to LIFECYCLE_SOURCE_SHA/LIFECYCLE_SOURCE_TREE. The script,
case manifest and logs must live outside the source checkout. No baseline commit
or selector is hard-coded. A narrative expected_failure is not a panic matcher.
"""

import argparse
from functools import lru_cache
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import signal
import stat
import subprocess
import sys
import threading
import time


ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
SUMMARY = re.compile(r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out;", re.M)
OUTCOME = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored(?:[^\n]*))$", re.M)
PANIC = re.compile(r"^thread [^\n]*panicked at (?P<location>[^\n]+)\n", re.M)
COMPILER_ERROR = re.compile(
    r"^\s*(?:error\[E\d+\]:|error: (?:could not compile|aborting due to|failed to (?:run custom build command|get|download|load)|"
    r"no matching package|no library targets|can't find library|unexpected argument|mismatched closing delimiter|unexpected closing delimiter|expected ))",
    re.M,
)
CRATES = {"crates/engine/": "craft-anything-engine", "crates/ai/": "craft-anything-ai", "crates/ui-egui/": "craft-anything-ui-egui"}
RAW_STRING = re.compile(rb'(?:b|c)?r(#{0,255})"')
CHARACTER = re.compile(rb"'(?:\\(?:[nrt0'\"\\]|x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\})|[^'\\\r\n])'")


def require(value, message):
    if not value:
        raise RuntimeError(message)


def emit(marker, value):
    print(marker, json.dumps(value, ensure_ascii=False, sort_keys=True), flush=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root)


def git_text(root, *args):
    return git(root, *args).decode("utf-8").strip()


def tracked_paths(root):
    return [os.fsdecode(p) for p in git(root, "ls-files", "-z").split(b"\0") if p]


def rust_code_mask(data):
    """Hide literals/comments without changing byte offsets or line breaks."""
    masked = bytearray(data)
    i = 0

    def hide(start, end):
        for position in range(start, end):
            if masked[position] not in (10, 13):
                masked[position] = 32

    while i < len(data):
        if data.startswith(b"//", i):
            end = data.find(b"\n", i)
            end = len(data) if end < 0 else end
        elif data.startswith(b"/*", i):
            end, depth = i + 2, 1
            while depth and end < len(data):
                if data.startswith(b"/*", end):
                    depth += 1
                    end += 2
                elif data.startswith(b"*/", end):
                    depth -= 1
                    end += 2
                else:
                    end += 1
            require(depth == 0, "unterminated Rust block comment")
        elif (i == 0 or not (chr(data[i - 1]).isalnum() or data[i - 1] == 95)) and (raw := RAW_STRING.match(data, i)):
            delimiter = b'"' + raw.group(1)
            closing = data.find(delimiter, raw.end())
            require(closing >= 0, "unterminated Rust raw string")
            end = closing + len(delimiter)
        elif data[i] == 34:
            end = i + 1
            closed = False
            while end < len(data):
                if data[end] == 92:
                    end += 2
                elif data[end] == 34:
                    end += 1
                    closed = True
                    break
                else:
                    end += 1
            require(closed, "unterminated Rust string")
        elif data[i] == 39 and (character := CHARACTER.match(data, i)):
            end = character.end()
        else:
            i += 1
            continue
        hide(i, end)
        i = end
    return bytes(masked)


@lru_cache(maxsize=128)
def inline_test_tail(data):
    """Find a cfg(test) inline module, never an external `mod name;` declaration.

    Also accept a positive test condition inside cfg(all(...)). Strings/comments
    are masked first, so examples inside Rust literals cannot become boundaries.
    Protect the complete attribute run and everything after the first such module.
    """
    code = rust_code_mask(data)
    attribute = re.compile(rb"#\s*\[")
    cursor = 0
    while found := attribute.search(code, cursor):
        start = found.start()
        cursor = start
        bodies = []
        while found := attribute.match(code, cursor):
            begin, end, depth = found.end(), found.end(), 1
            while depth and end < len(code):
                depth += (code[end] == 91) - (code[end] == 93)
                end += 1
            require(depth == 0, "unterminated Rust attribute")
            bodies.append(code[begin:end - 1])
            cursor = end
            while cursor < len(code) and chr(code[cursor]).isspace():
                cursor += 1
        test_cfg = any(
            re.fullmatch(rb"\s*cfg\s*\(\s*test\s*\)\s*", body)
            or (re.match(rb"\s*cfg\s*\(\s*all\s*\(", body) and re.search(rb"(?:^|[, (])test\s*(?:,|\))", body))
            for body in bodies
        )
        module = re.match(rb"(?:pub\s*(?:\([^)]*\)\s*)?)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{", code[cursor:])
        if test_cfg and module:
            line_start = data.rfind(b"\n", 0, start) + 1
            return line_start, data[line_start:]
    return None


def is_test_file(name):
    path = PurePosixPath(name)
    return "test" in path.name.lower() or any(part.lower() in ("test", "tests") for part in path.parts)


class Checkout:
    def __init__(self, root, source, tree, cases):
        self.root, self.source, self.tree = root, source, tree
        self.tracked = set(tracked_paths(root))
        self.originals = {}
        self.modes = {}
        for case in cases:
            name = case["path"]
            require(name in self.tracked and not is_test_file(name), name + ": mutation must target a tracked production file")
            path = root / name
            require(path.is_file() and not path.is_symlink() and path.resolve().is_relative_to(root), name + ": expected an in-checkout regular file")
            self.originals[name] = path.read_bytes()
            self.modes[name] = stat.S_IMODE(path.stat().st_mode)
        self.test_files = sorted(name for name in self.tracked if is_test_file(name))
        self.inline_files = set(self.originals)
        self.inline_files.update(case["panic"]["test_path"] for case in cases if case["panic"].get("test_path"))
        require(self.inline_files <= self.tracked, "a panic test_path is not tracked")
        self.tests = self.test_hashes()

    def test_hashes(self):
        result = {}
        for name in self.test_files:
            path = self.root / name
            require(path.is_file() and not path.is_symlink(), name + ": test file disappeared or became a link")
            result[name] = digest(path.read_bytes())
        for name in sorted(self.inline_files):
            path = self.root / name
            require(path.is_file() and not path.is_symlink(), name + ": inline-test source disappeared or became a link")
            tail = inline_test_tail(path.read_bytes())
            result[name + ":inline-test-tail"] = digest(tail[1]) if tail else None
        return result

    def guard(self, phase, mutation=None):
        require(git_text(self.root, "rev-parse", "HEAD") == self.source, phase + ": HEAD changed")
        require(git_text(self.root, "rev-parse", "HEAD^{tree}") == self.tree, phase + ": source tree changed")
        require(git_text(self.root, "write-tree") == self.tree, phase + ": index tree changed")
        subprocess.run(["git", "diff", "--cached", "--quiet", "--no-ext-diff"], cwd=self.root, check=True)
        changes = {os.fsdecode(p) for p in git(self.root, "diff", "--name-only", "-z", "--no-ext-diff").split(b"\0") if p}
        expected = {mutation[0]} if mutation else set()
        require(changes == expected, phase + ": unexpected tracked changes: " + repr(sorted(changes)))
        for name, original in self.originals.items():
            path = self.root / name
            require(path.is_file() and not path.is_symlink(), phase + ": production file is not regular: " + name)
            wanted = mutation[1] if mutation and name == mutation[0] else original
            require(path.read_bytes() == wanted, phase + ": unexpected production bytes: " + name)
            require(stat.S_IMODE(path.stat().st_mode) == self.modes[name], phase + ": production mode changed: " + name)
        require(not git(self.root, "ls-files", "--others", "--exclude-standard", "-z"), phase + ": nonignored untracked source files appeared")
        require(self.test_hashes() == self.tests, phase + ": test bytes or inline module boundaries changed")
        emit("NEGATIVE_CONTROL_SOURCE_CHECK", {"phase": phase, "source": self.source, "tree": self.tree, "index_tree": self.tree, "mutated_paths": sorted(expected), "test_hashes_unchanged": True})

    def mutation(self, case):
        original = self.originals[case["path"]]
        changed = original
        for replacement in case["replacements"]:
            before, after = replacement["before"].encode("utf-8"), replacement["after"].encode("utf-8")
            require(changed.count(before) == 1, case["name"] + ": before must match exactly once, got " + str(changed.count(before)))
            offset = changed.index(before)
            tail = inline_test_tail(changed)
            require(tail is None or offset + len(before) <= tail[0], case["name"] + ": replacement touches an inline test module tail")
            changed = changed.replace(before, after, 1)
        require(changed != original, case["name"] + ": replacements leave production unchanged")
        before_tail, after_tail = inline_test_tail(original), inline_test_tail(changed)
        require((before_tail[1] if before_tail else None) == (after_tail[1] if after_tail else None), case["name"] + ": replacement changes inline test bytes")
        return changed

    def restore(self, name):
        path = self.root / name
        if path.is_symlink():
            path.unlink()
        require(not path.exists() or path.is_file(), name + ": refusing to replace a directory during source restoration")
        if not path.exists() or path.read_bytes() != self.originals[name]:
            path.write_bytes(self.originals[name])
        if stat.S_IMODE(path.stat().st_mode) != self.modes[name]:
            path.chmod(self.modes[name])


def string_list(value, field, allow_empty=False):
    items = [value] if isinstance(value, str) else value
    require(isinstance(items, list) and (allow_empty or bool(items)), field + ": expected nonempty string or list")
    require(all(isinstance(item, str) and item for item in items), field + ": all substrings must be nonempty strings")
    return items


def load_cases(path):
    raw = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(raw, dict):
        raw = raw.get("cases", raw.get("production_only_negative_controls"))
    require(isinstance(raw, list) and bool(raw), "case manifest must contain a nonempty list")
    cases, names = [], set()
    for row in raw:
        require(isinstance(row, dict), "each case must be an object")
        name = row.get("name")
        require(isinstance(name, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", name), "invalid case name")
        require(name not in names, "duplicate case name: " + name)
        names.add(name)
        source_path = row.get("path")
        require(isinstance(source_path, str) and source_path.endswith(".rs"), name + ": missing Rust production path")
        parsed = PurePosixPath(source_path)
        require(not parsed.is_absolute() and ".." not in parsed.parts and str(parsed) == source_path and "\\" not in source_path, name + ": unsafe or noncanonical production path")
        selector = row.get("selector")
        require(isinstance(selector, str) and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*", selector), name + ": invalid exact test selector")
        crate = row.get("crate") or next((crate for prefix, crate in CRATES.items() if source_path.startswith(prefix)), None)
        require(isinstance(crate, str) and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", crate), name + ": provide an explicit crate")
        require("platforms" not in row or "linux" in row["platforms"], name + ": case does not apply to Linux; remove it explicitly rather than skipping")
        replacements = row.get("replacements")
        require(isinstance(replacements, list) and bool(replacements), name + ": no exact replacements")
        for replacement in replacements:
            require(isinstance(replacement, dict) and isinstance(replacement.get("before"), str) and bool(replacement["before"]), name + ": invalid before text")
            require(isinstance(replacement.get("after"), str) and replacement["before"] != replacement["after"], name + ": invalid or unchanged after text")
        detail = row.get("expected_first_panic", {})
        require(isinstance(detail, dict), name + ": expected_first_panic must be an object")
        expected = row.get("expected_panic", detail.get("message_contains"))
        panic = {"contains": string_list(expected, name + ".expected_panic"), "absent": string_list(detail.get("message_absent", []), name + ".message_absent", True)}
        for field in ("test_path", "assertion_anchor"):
            if field in detail:
                require(isinstance(detail[field], str) and bool(detail[field]), name + ": invalid " + field)
                panic[field] = detail[field]
        cases.append({"name": name, "path": source_path, "crate": crate, "selector": selector, "replacements": replacements, "panic": panic})
    return cases


def run_process(command, root, log_path, timeout):
    environment = os.environ.copy()
    environment["CARGO_TERM_COLOR"] = "never"
    environment.pop("RUST_TEST_NOCAPTURE", None)
    timed_out = threading.Event()
    started = time.monotonic()
    process = subprocess.Popen(command, cwd=root, env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", bufsize=1, start_new_session=True)

    def kill_group():
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    def expire():
        # A child can keep the output pipe open after cargo itself exits.
        timed_out.set()
        kill_group()

    timer = threading.Timer(timeout, expire)
    timer.daemon = True
    timer.start()
    output = []
    try:
        require(process.stdout is not None, "missing child output pipe")
        with log_path.open("w", encoding="utf-8") as log:
            for line in process.stdout:
                output.append(line)
                log.write(line)
                log.flush()
                print(line, end="", flush=True)
        returncode = process.wait()
    finally:
        timer.cancel()
        if process.poll() is None:
            kill_group()
            process.wait(timeout=10)
    text = ANSI.sub("", "".join(output)).replace("\r\n", "\n")
    return {"command": command, "returncode": returncode, "timed_out": timed_out.is_set(), "elapsed_seconds": round(time.monotonic() - started, 2), "log": str(log_path)}, text


def first_panic(output):
    found = PANIC.search(output)
    if not found:
        return None
    message = []
    for line in output[found.end():].splitlines():
        if re.match(r"^(?:stack backtrace:|note: (?:run with|Some details)|failures:|test result:|---- .* stdout ----|thread .*panicked at )", line):
            break
        message.append(line)
    location = found.group("location").rstrip(":")
    where = re.fullmatch(r"(.*):(\d+):(\d+)", location)
    return {"header": found.group(0).strip(), "message": "\n".join(message).strip(), "path": where.group(1) if where else None, "line": int(where.group(2)) if where else None, "column": int(where.group(3)) if where else None}


def test_invocation(case, negative, checkout, logs, timeout):
    label = ("negative-" if negative else "positive-") + case["name"]
    command = ["cargo", "test", "--locked", "-p", case["crate"], "--lib", case["selector"], "--", "--exact"]
    emit("NEGATIVE_CONTROL_RUN", {"case": case["name"], "negative": negative, "command": command})
    result, output = run_process(command, checkout.root, logs / (label + ".log"), timeout)
    summaries, outcomes = SUMMARY.findall(output), OUTCOME.findall(output)
    compiler_errors = [match.group(0).strip() for match in COMPILER_ERROR.finditer(output)]
    wanted = ("FAILED", "0", "1", "0", "0") if negative else ("ok", "1", "0", "0", "0")
    single = len(summaries) == 1 and summaries[0][:5] == wanted and outcomes == [(case["selector"], "FAILED" if negative else "ok")]
    result.update({"case": case["name"], "test": case["selector"], "crate": case["crate"], "summaries": summaries, "outcomes": outcomes, "compiler_errors": compiler_errors, "single_test_outcome": single})
    result["passed"] = result["returncode"] == (101 if negative else 0) and not result["timed_out"] and single and not compiler_errors
    if negative:
        panic = first_panic(output)
        expected = case["panic"]
        matching = bool(panic) and all(text in panic["message"] for text in expected["contains"]) and all(text not in panic["message"] for text in expected["absent"])
        if expected.get("test_path"):
            matching = matching and bool(panic["path"]) and (panic["path"].replace("\\", "/") == expected["test_path"] or panic["path"].replace("\\", "/").endswith("/" + expected["test_path"]))
        result.update({"first_panic": panic, "expected_first_panic": bool(matching), "panic_expectation": expected})
        result["passed"] = result["passed"] and bool(matching)
    emit("NEGATIVE_CONTROL_INVOCATION" if negative else "RESTORED_POSITIVE_INVOCATION", result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--source", default=os.environ.get("LIFECYCLE_SOURCE_SHA"))
    parser.add_argument("--tree", default=os.environ.get("LIFECYCLE_SOURCE_TREE"))
    parser.add_argument("--log-dir", type=Path)
    parser.add_argument("--timeout-seconds", type=int, default=1800)
    args = parser.parse_args()
    report = {"schema": 3, "source": args.source, "tree": args.tree, "preflight_builds": [], "negative": [], "positive_builds": [], "restored_positive": [], "errors": [], "passed": False}
    checkout = None
    logs = None
    cases = []
    safe = False
    try:
        require(sys.platform.startswith("linux"), "negative controls run only on Linux")
        require(args.source and re.fullmatch(r"[0-9a-f]{40}", args.source), "provide the exact source SHA")
        require(args.tree and re.fullmatch(r"[0-9a-f]{40}", args.tree), "provide the exact source tree SHA")
        require(0 < args.timeout_seconds <= 3600, "invalid command timeout")
        root = Path(git_text(Path.cwd(), "rev-parse", "--show-toplevel")).resolve()
        require(Path.cwd().resolve() == root, "run from the source checkout root")
        require(not Path(__file__).resolve().is_relative_to(root), "negative harness must be outside source")
        require(not args.cases.resolve().is_relative_to(root), "case manifest must be outside source")
        fallback = os.environ.get("LIFECYCLE_LOG_DIR") or os.environ.get("RUNNER_TEMP")
        require(args.log_dir is not None or fallback, "provide --log-dir or LIFECYCLE_LOG_DIR/RUNNER_TEMP")
        logs = (args.log_dir or Path(fallback) / "negative-v3").resolve()
        require(not logs.is_relative_to(root), "negative logs must be outside source")
        logs.mkdir(parents=True, exist_ok=True)
        cases = load_cases(args.cases)
        report.update({"case_count": len(cases), "case_manifest_sha256": digest(args.cases.read_bytes()), "crates": sorted({case["crate"] for case in cases})})
        checkout = Checkout(root, args.source, args.tree, cases)
        checkout.guard("initial")
        safe = True
        manifest = json.dumps(checkout.tests, sort_keys=True, indent=2) + "\n"
        (logs / "test-hashes-before.json").write_text(manifest, encoding="utf-8")
        report["test_hashes_manifest"] = {"path": str(logs / "test-hashes-before.json"), "count": len(checkout.tests), "sha256": digest(manifest.encode("utf-8"))}
        emit("NEGATIVE_CONTROL_INPUT", {key: value for key, value in report.items() if key not in ("initial_test_hashes", "negative", "restored_positive", "positive_builds")})
        # Compile every original library test target before changing production. An
        # unrelated source error must stop the run before it can obscure any control.
        for crate in report["crates"]:
            checkout.guard("before-preflight-build-" + crate)
            command = ["cargo", "test", "--locked", "-p", crate, "--lib", "--no-run"]
            emit("SOURCE_PREFLIGHT_BUILD_RUN", {"crate": crate, "command": command})
            result, output = run_process(command, root, logs / ("preflight-build-" + crate + ".log"), args.timeout_seconds)
            compiler_errors = [match.group(0).strip() for match in COMPILER_ERROR.finditer(output)]
            result.update({"crate": crate, "compiler_errors": compiler_errors, "passed": result["returncode"] == 0 and not result["timed_out"] and not compiler_errors})
            report["preflight_builds"].append(result)
            emit("SOURCE_PREFLIGHT_BUILD", result)
            checkout.guard("after-preflight-build-" + crate)
            require(result["passed"], "original-source test compilation failed for " + crate + "; no production controls were run")
        for case in cases:
            result = {"case": case["name"], "test": case["selector"], "crate": case["crate"], "passed": False}
            try:
                checkout.guard("before-" + case["name"])
                changed = checkout.mutation(case)
                expected = case["panic"]
                if expected.get("assertion_anchor"):
                    require(expected.get("test_path"), case["name"] + ": assertion_anchor needs test_path")
                    test_bytes = changed if expected["test_path"] == case["path"] else (root / expected["test_path"]).read_bytes()
                    anchor = expected["assertion_anchor"].encode("utf-8")
                    require(test_bytes.count(anchor) == 1, case["name"] + ": assertion anchor must match exactly once after formatting")
                    result["assertion_anchor_line"] = test_bytes[:test_bytes.index(anchor)].count(b"\n") + 1
                (root / case["path"]).write_bytes(changed)
                checkout.guard("mutated-" + case["name"], (case["path"], changed))
                result.update(test_invocation(case, True, checkout, logs, args.timeout_seconds))
                checkout.guard("tested-" + case["name"], (case["path"], changed))
            except Exception as error:
                result.update({"passed": False, "error": type(error).__name__ + ": " + str(error)})
                emit("NEGATIVE_CONTROL_CASE_ERROR", result)
            finally:
                try:
                    checkout.restore(case["path"])
                    checkout.guard("restored-" + case["name"])
                    result["source_restored_byte_for_byte"] = True
                    emit("NEGATIVE_CONTROL_RESTORATION", {"case": case["name"], "source_restored_byte_for_byte": True, "test_hashes_unchanged": True})
                except Exception as error:
                    safe = False
                    result.update({"passed": False, "restoration_error": type(error).__name__ + ": " + str(error)})
            report["negative"].append(result)
            if not safe:
                break
        # Mutations are all restored before any positive rebuild or rerun. This avoids
        # alternating restored/old builds for every case and never reuses mutant code.
        if safe:
            for crate in report["crates"]:
                checkout.guard("before-positive-build-" + crate)
                command = ["cargo", "test", "--locked", "-p", crate, "--lib", "--no-run"]
                emit("RESTORED_POSITIVE_BUILD_RUN", {"crate": crate, "command": command})
                result, output = run_process(command, root, logs / ("positive-build-" + crate + ".log"), args.timeout_seconds)
                result.update({"crate": crate, "passed": result["returncode"] == 0 and not result["timed_out"] and not COMPILER_ERROR.search(output)})
                report["positive_builds"].append(result)
                emit("RESTORED_POSITIVE_BUILD", result)
                checkout.guard("after-positive-build-" + crate)
            for case in cases:
                checkout.guard("before-positive-" + case["name"])
                result = test_invocation(case, False, checkout, logs, args.timeout_seconds)
                report["restored_positive"].append(result)
                checkout.guard("after-positive-" + case["name"])
    except BaseException as error:
        report["errors"].append(type(error).__name__ + ": " + str(error))
        emit("NEGATIVE_CONTROL_ERROR", report["errors"][-1])
    finally:
        if checkout is not None:
            try:
                for name in checkout.originals:
                    checkout.restore(name)
                checkout.guard("final")
                report.update({"source_restored_byte_for_byte": True, "test_hashes_unchanged": True, "final_source_guard_passed": True})
            except Exception as error:
                report.update({"final_source_guard_passed": False, "final_guard_error": type(error).__name__ + ": " + str(error)})
        complete = len(report["negative"]) == len(cases) == len(report["restored_positive"]) and bool(cases)
        preflight = len(report["preflight_builds"]) == len(report.get("crates", [])) and all(item["passed"] for item in report["preflight_builds"])
        builds = len(report["positive_builds"]) == len(report.get("crates", [])) and all(item["passed"] for item in report["positive_builds"])
        report["passed"] = complete and preflight and builds and not report["errors"] and bool(report.get("final_source_guard_passed")) and all(item["passed"] for item in report["negative"] + report["restored_positive"])
        if logs is not None:
            (logs / "negative-summary.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        emit("NEGATIVE_CONTROL_COMPLETE", report)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
