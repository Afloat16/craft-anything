"""Run the already-built native Windows regressions with a bounded runtime."""

import shutil
import subprocess
import sys


cargo = shutil.which("cargo")
if cargo is None:
    raise SystemExit("cargo is not on PATH after the shared setup")

commands = [
    [cargo, "test", "--locked", "-p", "craft-anything-engine", "--lib", "inbox::"],
    [
        cargo, "test", "--locked", "-p", "craft-anything-platform", "--lib",
        "fs::tests::lock_files_are_regular_private_and_do_not_create_parent_directories",
        "--", "--exact",
    ],
]

for command in commands:
    print("Running bounded native check:", " ".join(command), flush=True)
    process = subprocess.Popen(command)
    try:
        result = process.wait(timeout=180)
    except subprocess.TimeoutExpired:
        print("Native check exceeded 180 seconds; stopping only its process tree.", flush=True)
        subprocess.run(["taskkill.exe", "/PID", str(process.pid), "/T", "/F"], check=False)
        raise SystemExit(124)
    if result != 0:
        raise SystemExit(result)

print("Both focused native Windows checks completed within their runtime limits.", flush=True)
