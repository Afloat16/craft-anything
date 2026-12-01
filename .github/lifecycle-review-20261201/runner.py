import base64
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


source = os.environ["LIFECYCLE_SOURCE_SHA"]
original_tree = os.environ["LIFECYCLE_SOURCE_TREE"]
mode = sys.argv[1]
logs = Path(os.environ["LIFECYCLE_LOG_DIR"])
logs.mkdir(parents=True, exist_ok=True)


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


assert mode in ("linux", "windows")
assert git("rev-parse", "HEAD") == source
assert git("rev-parse", "HEAD^{tree}") == original_tree
assert not logs.resolve().is_relative_to(Path.cwd().resolve())

# The official bootstrap provides this pinned font checkout. Keep it and all
# validation files outside the source checkout so the unchanged secret scanner
# sees only the source under review.
fonts = Path("craft-fonts")
assert fonts.is_dir() and not fonts.is_symlink()
fonts_pin = "b076417b5880bd4154bd22f00695b1d28c6bea83"
assert git("-C", str(fonts), "rev-parse", "HEAD") == fonts_pin
relative_fonts = Path(os.environ["CRAFT_FONTS_DIR"]).resolve().relative_to(fonts.resolve())
fonts_destination = Path(os.environ["RUNNER_TEMP"]) / "lifecycle-review-craft-fonts"
assert not fonts_destination.exists()
shutil.move(str(fonts), str(fonts_destination))
os.environ["CRAFT_FONTS_DIR"] = str(fonts_destination / relative_fonts)
with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
    environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
print("BOOTSTRAP_FONTS_MOVED", fonts_pin, "outside source checkout", flush=True)


def run(label, args, failures=(), tests=False):
    print("RUN", label, " ".join(args), flush=True)
    result = subprocess.run(
        args, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=3600
    )
    (logs / (label + ".log")).write_text(result.stdout, encoding="utf-8")
    for line in result.stdout.splitlines():
        if re.search(
            r"^test result:|^running \d+ tests?|^error:|^error\[|panicked at|^test .* FAILED|: ok$",
            line,
        ):
            print(line, flush=True)
    if failures:
        if not (
            result.returncode
            and "test result: FAILED" in result.stdout
            and "error[E" not in result.stdout
            and all(failure in result.stdout for failure in failures)
        ):
            print(result.stdout[-18000:], flush=True)
            raise RuntimeError(label + " did not reach all expected runtime assertions")
    elif result.returncode:
        print(result.stdout[-18000:], flush=True)
        raise RuntimeError(label + " failed with " + str(result.returncode))
    elif tests and not re.search(r"test result: ok\. [1-9]\d* passed;", result.stdout):
        raise RuntimeError(label + " completed no passing tests")
    print("RESULT", label, result.returncode, flush=True)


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
if patch:
    print("FORMAT_REQUIRES_SOURCE_UPDATE; no build or source tests have run", flush=True)
    raise SystemExit(2)
assert formatted_tree == original_tree

print("FORMAT_COMPLETE", source, original_tree, flush=True)
