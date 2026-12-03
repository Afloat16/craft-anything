import json
import os
from pathlib import Path
import subprocess
import sys

source = "b660583997c22650a03bfda4d7255d482ce0011c"
tree = "f4373b7553c3d2127afc015b3bf4147364ab0a7f"
selector = Path(os.environ["SELECTOR_SCRIPT"]).resolve()
root = Path.cwd()

def git(*args, input=None):
    return subprocess.run(["git", *args], input=input, text=True, check=True,
                          capture_output=True).stdout.strip()

def clean():
    assert git("rev-parse", "HEAD") == source
    assert git("rev-parse", "HEAD^{tree}") == tree
    assert not git("status", "--porcelain", "--untracked-files=no")

clean()
cases = [
    ("docs-only", "pull_request", [], "docs/ROADMAP.md", ["ubuntu-24.04"]),
    ("platform-source", "pull_request", [], "crates/platform/src/lib.rs", ["ubuntu-24.04", "windows-2022"]),
    ("workflow", "pull_request", [], ".github/workflows/ci.yml", ["ubuntu-24.04", "windows-2022"]),
    ("lockfile", "pull_request", [], "Cargo.lock", ["ubuntu-24.04", "windows-2022"]),
    ("full-ci-docs", "pull_request", ["full-ci"], "docs/ROADMAP.md", ["ubuntu-24.04", "windows-2022"]),
    ("main-push", "push", [], None, ["ubuntu-24.04", "windows-2022"]),
    ("manual-dispatch", "workflow_dispatch", [], None, ["ubuntu-24.04", "windows-2022"]),
]
results = []
for name, event, labels, changed, expected in cases:
    try:
        if changed:
            path = root / changed
            path.write_bytes(path.read_bytes() + b"\n")
            git("add", "--", changed)
            fixture_tree = git("write-tree")
            fixture = git("-c", "user.name=CI validation", "-c", "user.email=ci-validation@example.invalid",
                          "commit-tree", fixture_tree, "-p", source, input="Temporary selector fixture\n")
            git("checkout", "--detach", fixture)
        output = Path(os.environ["RUNNER_TEMP"]) / (name + "-selection")
        if output.exists():
            output.unlink()
        env = {**os.environ, "EVENT": event, "LABELS": json.dumps(labels), "GITHUB_OUTPUT": str(output)}
        cmd = [sys.executable, str(selector), "--os", '["ubuntu-24.04","windows-2022"]',
               "--select-os", '["windows-2022"]', "--crates", "craft-anything-platform",
               "--label", "full-ci"]
        p = subprocess.run(cmd, env=env, text=True, capture_output=True, check=True)
        print(p.stdout, end="")
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        actual = json.loads(values["os"])
        assert actual == expected, (name, actual, expected)
        result = {"case": name, "os": actual, "reason": values["reason"]}
        results.append(result)
        print("PASS", json.dumps(result))
    finally:
        git("checkout", "--detach", source)
        clean()
print("All 7 selection scenarios passed; exact source and clean tracked tree restored.")
with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
    out.write("\n| Scenario | Selected runners | Reason |\n| --- | --- | --- |\n")
    for result in results:
        out.write("| " + result["case"] + " | " + ", ".join(result["os"]) + " | " + result["reason"] + " |\n")
