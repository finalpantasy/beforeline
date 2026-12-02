import argparse
import subprocess
from pathlib import Path


parser = argparse.ArgumentParser()
parser.add_argument("executable", type=Path)
parser.add_argument("image", type=Path)
parser.add_argument("--history", action="store_true")
parser.add_argument("--welcome", action="store_true")
parser.add_argument("--compact", action="store_true")
args = parser.parse_args()

image = args.image.resolve()
image.parent.mkdir(parents=True, exist_ok=True)
command = [str(args.executable.resolve()), "--capture", str(image)]
if not args.welcome:
    command.append("--demo")
if args.history:
    command.append("--capture-history")
if args.compact:
    command.append("--capture-compact")
result = subprocess.run(
    command,
    capture_output=True,
    text=True,
    encoding="utf-8",
    errors="replace",
    timeout=65,
)
if result.returncode:
    raise RuntimeError(f"Beforeline exited {result.returncode}\n{result.stdout}\n{result.stderr}")
assert image.stat().st_size > 50_000
assert image.read_bytes().startswith(b"\x89PNG\r\n\x1a\n")
print(f"Captured the native Beforeline demo: {image.name}")
