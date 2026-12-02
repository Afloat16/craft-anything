"""Format an immutable source candidate and publish only its formatting child."""
import os
import json
from pathlib import Path
import re
import subprocess

def run(*args):
    subprocess.run(args, check=True)

def output(*args):
    return subprocess.check_output(args, text=True).strip()

source = os.environ["SOURCE_SHA"]
branch = os.environ["SOURCE_BRANCH"]
assert re.fullmatch(r"[0-9a-f]{40}", source)
assert branch == "validation/20261202-review6150485344-source"
run("git", "fetch", "--no-tags", "--depth=1", "origin", source)
run("git", "checkout", "--detach", source)
run("rustup", "toolchain", "install", "1.100.1", "--profile", "minimal", "--component", "rustfmt")
run("rustup", "default", "1.100.1")
# Match xtask/src/fmt.rs exactly without compiling its Engine dependency just to
# invoke rustfmt. The canonical xtask check still runs on every native platform.
metadata = json.loads(output("cargo", "metadata", "--no-deps", "--format-version", "1"))
targets = sorted({
    (target.get("edition", package["edition"]), target["src_path"])
    for package in metadata["packages"]
    for target in package["targets"]
})
batches = []
size = 0
for edition, path in targets:
    cost = len(path.encode("utf-8")) + 1
    if batches and batches[-1][0] == edition and size + cost <= 16000:
        batches[-1][1].append(path)
    else:
        batches.append((edition, [path]))
        size = 0
    size += cost
for edition, batch in batches:
    run(os.environ.get("RUSTFMT", "rustfmt"), "--edition", edition, *batch)
run("git", "diff", "--check")
changed = output("git", "diff", "--name-only").splitlines()
allowed = set(os.environ["SOURCE_FILES"].splitlines())
assert set(changed).issubset(allowed), "format changed a file outside this follow-up"
print("FORMATTING_DIFF_BEGIN", flush=True)
run("git", "diff", "--no-ext-diff")
print("FORMATTING_DIFF_END", flush=True)
if changed:
    run("git", "config", "user.name", output("git", "show", "-s", "--format=%an", source))
    run("git", "config", "user.email", output("git", "show", "-s", "--format=%ae", source))
    run("git", "add", "--", *changed)
    run("git", "commit", "-m", "Format lifecycle review follow-up")
    observed = output("git", "ls-remote", "origin", "refs/heads/" + branch).split()[0]
    assert observed == source, "validation source branch advanced independently"
    run("git", "push", "origin", "HEAD:refs/heads/" + branch)
run("git", "diff", "--exit-code")
sha = output("git", "rev-parse", "HEAD")
tree = output("git", "rev-parse", "HEAD^{tree}")
assert not output("git", "status", "--porcelain", "--untracked-files=all")
print("FORMATTED_SOURCE", sha, tree, flush=True)
with Path(os.environ["GITHUB_OUTPUT"]).open("a") as handle:
    handle.write("source=" + sha + "\n")
    handle.write("tree=" + tree + "\n")

