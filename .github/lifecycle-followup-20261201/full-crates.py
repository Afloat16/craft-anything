import base64
import os
from pathlib import Path
import re
import subprocess
import sys

logs = Path(os.environ["LIFECYCLE_LOG_DIR"])
logs.mkdir(parents=True, exist_ok=True)
source = os.environ["LIFECYCLE_SOURCE_SHA"]
original_tree = os.environ["LIFECYCLE_SOURCE_TREE"]
mode = sys.argv[1]
def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()
assert git("rev-parse", "HEAD") == source
assert git("rev-parse", "HEAD^{tree}") == original_tree

def run(label, args, failure=None, tests=False):
    print("RUN", label, " ".join(args), flush=True)
    p = subprocess.run(args, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=2700)
    (logs / (label + ".log")).write_text(p.stdout, encoding="utf-8")
    for line in p.stdout.splitlines():
        if re.search(r"^test result:|^running \d+ tests?|^error:|^error\[|panicked at|^test .* FAILED|^error:", line):
            print(line, flush=True)
    if failure is None:
        if p.returncode:
            print(p.stdout[-18000:], flush=True)
            raise RuntimeError(label + " failed with " + str(p.returncode))
        if tests and not re.search(r"running [1-9]\d* tests?", p.stdout):
            raise RuntimeError(label + " ran no tests")
    elif not (p.returncode and "test result: FAILED" in p.stdout and failure in p.stdout and "error[E" not in p.stdout):
        print(p.stdout[-18000:], flush=True)
        raise RuntimeError(label + " did not reach its expected runtime assertion")
    print("RESULT", label, p.returncode, flush=True)

run("format", ["cargo", "xtask", "fmt"])
patch = subprocess.check_output(["git", "diff", "--binary"])
(logs / "format.patch").write_bytes(patch)
encoded_patch = base64.b64encode(patch).decode()
print("FORMAT_PATCH_B64_LENGTH=" + str(len(encoded_patch)), flush=True)
for offset in range(0, len(encoded_patch), 12000):
    print("FORMAT_PATCH_B64_CHUNK=" + str(offset) + ":" + encoded_patch[offset:offset + 12000], flush=True)
subprocess.run(["git", "add", "-u"], check=True)
formatted_tree = git("write-tree")
print("VALIDATED_SOURCE", source, "ORIGINAL_TREE", original_tree, "FORMATTED_TREE", formatted_tree, flush=True)

def clean():
    subprocess.run(["git", "diff", "--exit-code"], check=True)
    assert git("write-tree") == formatted_tree
    assert git("rev-parse", "HEAD") == source
    print("SOURCE_CHECK", source, formatted_tree, "clean", flush=True)

run("cli-build", ["cargo", "build", "-p", "craft-anything-cli"])
clean()
run("full-crates", ["cargo", "test", "-p", "craft-anything-engine", "-p", "craft-anything-ai", "-p", "craft-anything-ui-egui"], tests=True)
clean()
print("VALIDATION_COMPLETE", mode, source, formatted_tree, flush=True)
