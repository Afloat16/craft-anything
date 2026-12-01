import os
from pathlib import Path
import subprocess

source = os.environ["LIFECYCLE_SOURCE_SHA"]
tree = os.environ["LIFECYCLE_SOURCE_TREE"]
logs = Path(os.environ["LIFECYCLE_LOG_DIR"])
logs.mkdir(parents=True, exist_ok=True)
summary = logs / "source-and-gates.log"

def note(*parts):
    line = " ".join(str(part) for part in parts)
    print(line, flush=True)
    with summary.open("a", encoding="utf-8") as stream:
        stream.write(line + "\n")

def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()

def clean():
    assert git("rev-parse", "HEAD") == source
    assert git("rev-parse", "HEAD^{tree}") == tree
    assert git("write-tree") == tree
    subprocess.run(["git", "diff", "--exit-code"], check=True)
    subprocess.run(["git", "diff", "--cached", "--exit-code"], check=True)
    note("SOURCE_CHECK", source, tree, "clean")

def run(label, args):
    note("RUN", label, " ".join(args))
    # Stream compiler/check output directly so an active command has visible progress.
    completed = subprocess.run(args, timeout=2700)
    note("RESULT", label, completed.returncode)
    if completed.returncode:
        raise SystemExit(completed.returncode)
    clean()

clean()
note("VALIDATED_SOURCE", source, "ORIGINAL_TREE", tree, "FORMATTED_TREE", tree)
run("clippy", ["cargo", "clippy", "-p", "craft-anything-engine", "-p", "craft-anything-ai", "-p", "craft-anything-ui-egui", "--all-targets", "--", "-D", "warnings"])
for gate in ["layers", "locks", "secrets"]:
    run(gate, ["cargo", "xtask", gate])
note("STATIC_VALIDATION_COMPLETE", source, tree)
