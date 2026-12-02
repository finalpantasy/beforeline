#!/usr/bin/env python3
"""Independent Beforeline executable acceptance checks (Python stdlib only).

Usage: python tests/acceptance.py --exe PATH_TO_BEFORELINE
Creates only disposable fixtures beside this script. Retains them and report.json
for inspection; never reads a user project or builds an executable.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import traceback
from typing import Any


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def tree(root: Path) -> dict[str, Any]:
    """Record bytes, including zero-byte files, and every directory."""
    require(root.is_dir(), f"Missing directory: {root}")
    result: dict[str, Any] = {}
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), f"Unexpected symlink in fixture: {path}")
        relative = path.relative_to(root).as_posix()
        result[relative] = None if path.is_dir() else path.read_bytes()
    return result


def fingerprint(root: Path) -> tuple[Any, ...]:
    return (("", None, root.stat().st_mtime_ns),) + tuple(
        (name, data, (root / name).stat().st_mtime_ns)
        for name, data in tree(root).items())


def json_values(raw: str) -> list[Any]:
    """Accept compact or pretty JSON values, including a watch JSON stream."""
    decoder = json.JSONDecoder()
    values = []
    cursor = 0
    while cursor < len(raw):
        while cursor < len(raw) and raw[cursor].isspace():
            cursor += 1
        if cursor == len(raw):
            break
        value, cursor = decoder.raw_decode(raw, cursor)
        values.append(value)
    return values


class Acceptance:
    def __init__(self, exe: Path, work: Path) -> None:
        self.exe = exe
        self.work = work
        self.root = work / "source"
        self.vault = work / "vault"
        self.parent = work / "recoveries"
        self.root.mkdir()
        self.parent.mkdir()
        self.commands: list[dict[str, Any]] = []
        self.checks: list[str] = []

    def command(self, *args: Any, success: bool = True,
                protect_source: bool = True,
                expect_json: bool = True) -> tuple[Any, subprocess.CompletedProcess[str]]:
        existed = self.root.exists()
        before = fingerprint(self.root) if protect_source and existed else None
        command = [str(self.exe), *(str(arg) for arg in args)]
        result = subprocess.run(command, capture_output=True, text=True,
                                encoding="utf-8", errors="strict", timeout=30,
                                cwd=self.work)
        self.commands.append({"args": command[1:], "returncode": result.returncode,
                              "stdout": result.stdout, "stderr": result.stderr})
        if protect_source:
            require(self.root.exists() == existed,
                    f"Command created or removed source: {command[1:]}")
            if before is not None:
                require(fingerprint(self.root) == before,
                        f"Command mutated source: {command[1:]}")
        require((result.returncode == 0) == success,
                f"Unexpected exit {result.returncode}: {command[1:]}\n"
                f"stdout: {result.stdout}\nstderr: {result.stderr}")
        if not expect_json:
            return None, result
        if not result.stdout.strip():
            require(not success, f"Successful command emitted no JSON: {command[1:]}")
            return None, result
        try:
            values = json_values(result.stdout)
        except (ValueError, json.JSONDecodeError):
            if success:
                raise AssertionError(f"Success output is not JSON: {result.stdout!r}")
            return None, result
        require(len(values) == 1, f"Expected one JSON result: {result.stdout!r}")
        return values[0], result

    def checkpoint(self, label: str, force: bool = False) -> str:
        args = ["checkpoint", "--vault", self.vault, "--label", label]
        if force:
            args.append("--force")
        summary, _ = self.command(*args)
        require(isinstance(summary, dict) and isinstance(summary.get("id"), str),
                f"Checkpoint lacks string id: {summary!r}")
        return summary["id"]

    def history(self) -> list[dict[str, Any]]:
        value, _ = self.command("history", "--vault", self.vault)
        require(isinstance(value, list), f"History is not an array: {value!r}")
        require(all(isinstance(item, dict) and isinstance(item.get("id"), str)
                    for item in value), "History contains an invalid summary")
        return value

    def recover(self, snapshot: str, expected: dict[str, Any],
                *selections: str) -> Path:
        before_parent = tree(self.parent)
        args: list[Any] = ["recover", "--vault", self.vault, "--at", snapshot,
                           "--into", self.parent]
        for selection in selections:
            args.extend(["--path", selection])
        value, _ = self.command(*args)
        require(isinstance(value, dict) and isinstance(value.get("path"), str),
                f"Recovery lacks output path: {value!r}")
        destination = Path(value["path"])
        if not destination.is_absolute():
            destination = self.work / destination
        # Windows can return \\?\-prefixed paths; compare directory identity
        # instead of spelling, and retain that path for long-path byte checks.
        require(destination.is_dir() and destination.parent.samefile(self.parent),
                f"Recovery did not create a child in requested parent: {destination}")
        require(tree(destination) == expected,
                f"Recovered tree differs for snapshot {snapshot}: {destination}")
        file_values = [data for data in expected.values() if data is not None]
        require(value.get("files") == len(file_values), f"Wrong recovered file count: {value}")
        require(value.get("bytes") == sum(map(len, file_values)),
                f"Wrong recovered byte count: {value}")
        for relative, data in before_parent.items():
            path = self.parent / relative
            require(path.exists() and (None if path.is_dir() else path.read_bytes()) == data,
                    f"Recovery overwrote preexisting parent content: {path}")
        return destination

    def rejected_recovery(self, snapshot: str, selection: str) -> None:
        before = tree(self.parent)
        self.command("recover", "--vault", self.vault, "--at", snapshot,
                     "--into", self.parent, "--path", selection, success=False)
        require(tree(self.parent) == before,
                f"Rejected selection left files or directories: {selection!r}")

    def run(self) -> None:
        payload = bytes(range(256)) * 17 + b"\x00BEFORELINE independent binary fixture\xff"
        fixtures = {
            "notes.txt": b"first draft\r\n",
            "media/payload.bin": payload,
            "\u6587\u4ef6/na\u00efve \U0001f9ea.txt": "Unicode: caf\u00e9, \u6771\u4eac, \u03bb\n".encode(),
            "rename-me.txt": b"unique rename candidate 6208499\n",
            "dupe-a.txt": b"identical duplicate content\n",
            "dupe-b.txt": b"identical duplicate content\n",
            "delete.txt": b"recover this deleted file\n",
            "zero.bin": b"",
        }
        for relative, data in fixtures.items():
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        (self.root / "empty/deep").mkdir(parents=True)
        first_tree = tree(self.root)
        self.command("init", "--root", self.root, "--vault", self.vault, expect_json=False)
        first = self.checkpoint("independent baseline", force=True)
        before = self.history()
        unchanged, _ = self.command("checkpoint", "--vault", self.vault)
        require(unchanged is None, f"Unchanged checkpoint was not null: {unchanged!r}")
        require(self.history() == before, "No-change checkpoint changed history")
        self.checks.append("initial checkpoint and unchanged checkpoint deduplication")

        (self.root / "notes.txt").write_bytes(b"second draft\nwith another line\n")
        (self.root / "media/payload.bin").write_bytes(payload + b"changed\x00\xff")
        (self.root / "nested").mkdir()
        (self.root / "rename-me.txt").rename(self.root / "nested/renamed.txt")
        (self.root / "dupes").mkdir()
        (self.root / "dupe-a.txt").rename(self.root / "dupes/new-a.txt")
        (self.root / "dupe-b.txt").rename(self.root / "dupes/new-b.txt")
        (self.root / "delete.txt").unlink()
        (self.root / "added.txt").write_bytes(b"new file\n")
        second_tree = tree(self.root)
        second = self.checkpoint("mixed edits and renames")
        require(first != second, "Changed checkpoint reused previous id")
        history = self.history()
        require(history[0]["id"] == second and
                next(i for i, row in enumerate(history) if row["id"] == first) > 0,
                "History is not newest first")
        changes, _ = self.command("diff", "--vault", self.vault,
                                  "--from", first, "--to", second)
        require(isinstance(changes, list), f"Diff is not an array: {changes!r}")
        for change in changes:
            require(isinstance(change, dict) and isinstance(change.get("kind"), str)
                    and re.fullmatch(r"[a-z]+(?:_[a-z]+)*", change["kind"]) is not None,
                    f"Invalid snake_case diff kind: {change!r}")
        renamed = [row for row in changes if row["kind"] == "moved"]
        require(any(row.get("path") == "nested/renamed.txt" and
                    row.get("before_path") == "rename-me.txt" for row in renamed),
                f"Unique content rename was not recognized: {changes!r}")
        ambiguous_paths = {"dupe-a.txt", "dupe-b.txt", "dupes/new-a.txt", "dupes/new-b.txt"}
        require(not any(row.get("path") in ambiguous_paths or
                        row.get("before_path") in ambiguous_paths for row in renamed),
                "Ambiguous duplicate content was claimed as a definite rename")
        for name in ambiguous_paths | {"notes.txt", "media/payload.bin", "delete.txt", "added.txt"}:
            require(any(row.get("path") == name or row.get("before_path") == name
                        for row in changes), f"Diff omitted {name}")
        for name, kind in [("notes.txt", "modified"), ("media/payload.bin", "modified"),
                           ("delete.txt", "removed"), ("added.txt", "added"),
                           ("dupe-a.txt", "removed"), ("dupe-b.txt", "removed"),
                           ("dupes/new-a.txt", "added"), ("dupes/new-b.txt", "added")]:
            require(any(row.get("path") == name and row["kind"] == kind for row in changes),
                    f"Diff did not report {name} as {kind}: {changes!r}")
        self.checks.append("diff covers edits, adds, deletes, unique rename and ambiguous duplicates")
        preview, _ = self.command("preview", "--vault", self.vault, "--from", first,
                                  "--to", second, "--path", "notes.txt")
        require(isinstance(preview, dict), f"Preview is not a JSON object: {preview!r}")
        preview_text = json.dumps(preview, ensure_ascii=False).lower()
        require("text" in preview_text and all(fragment in preview_text for fragment in
                ["first draft", "second draft", "with another line"]),
                f"Text preview omits old or new lines: {preview!r}")
        self.checks.append("text preview shows the removed and added content")

        def ask(question: str) -> dict[str, Any]:
            answer, _ = self.command("ask", "--vault", self.vault, "--from", first,
                                     "--to", second, "--question", question)
            require(isinstance(answer, dict), f"History search returned an invalid answer: {answer!r}")
            return answer

        overview = ask("What changed?")
        require(overview["heading"] == f"{len(changes)} files changed" and
                overview["action"]["before"] == first and overview["action"]["after"] == second,
                f"History search summary did not match the comparison: {overview!r}")
        moves = ask("What moved?")
        require(moves["heading"] == "1 file moved" and moves["action"]["filter"] == "moved"
                and moves["evidence"][0]["label"] == "nested/renamed.txt",
                f"History search did not identify the unique move: {moves!r}")
        found = ask("delete.txt")
        require(found["evidence"][0]["checkpoint"] == first
                and found["evidence"][0]["label"] == "delete.txt",
                f"History search missed the file that only exists in history: {found!r}")
        recovery = ask("Which checkpoint should I restore?")
        require(recovery["action"]["before"] == first and tree(self.parent) == {},
                f"Recovery guidance did not remain a read-only recommendation: {recovery!r}")
        no_match = ask("Find nonexistent-file-921.txt")
        require(no_match["evidence"] == [] and no_match["action"] is None,
                f"History search fabricated a file location: {no_match!r}")
        self.checks.append("History search grounds change counts, moves, historical search, and recovery guidance in the vault")

        (self.parent / "keep.txt").write_bytes(b"existing parent content must survive\n")
        old_recovery = self.recover(first, first_tree)
        self.recover(second, second_tree)
        self.recover(first, first_tree)  # Repeating recovery must preserve its previous output.
        require(tree(old_recovery) == first_tree, "Repeated recovery overwrote old output")
        selected = {name: data for name, data in first_tree.items()
                    if name in {"media", "empty", "empty/deep", "media/payload.bin"}}
        self.recover(first, selected, "media", "empty")
        self.recover(first, {"media": None, "media/payload.bin": payload},
                     "media/payload.bin")
        for invalid in ["../outside", "/absolute", "missing-file.txt", str(self.root / "notes.txt")]:
            self.rejected_recovery(first, invalid)
        self.command("recover", "--vault", self.vault, "--at", first,
                     "--into", self.root, success=False)
        self.checks.append("full and selected recovery match bytes, Unicode and empty directories")
        self.checks.append("recovery preserves source and preexisting output; unsafe selections rejected")

        healthy, _ = self.command("verify", "--vault", self.vault)
        require(isinstance(healthy, dict) and healthy.get("issues") == [],
                f"Healthy verification did not report empty issues: {healthy!r}")
        require(ask("Verify vault")["heading"] == "Vault verified", "History search failed to verify a healthy vault")
        self.checks.append("healthy vault integrity verification")
        self.watch()

        if os.name != "nt":
            outside = self.work / "outside.txt"
            outside.write_bytes(b"outside the monitored folder\n")
            shortcut = self.root / "external-link.txt"
            expected = tree(self.root)
            shortcut.symlink_to(outside)
            try:
                result, _ = self.command("checkpoint", "--vault", self.vault, "--force",
                                         "--label", "link fixture", protect_source=False)
                require(result["warnings"] > 0, "Capture did not warn about an external link")
                require(shortcut.is_symlink(), "Capture modified the source link")
            finally:
                shortcut.unlink()
            self.recover(result["id"], expected)
            self.checks.append("external symbolic links are skipped and excluded from recovery")

        latest = self.history()[0]["id"]
        latest_tree = tree(self.root)
        self.root.rename(self.work / "source-offline")
        self.recover(first, first_tree)
        self.recover(latest, latest_tree)
        require(not self.root.exists(), "Recovery recreated the missing source folder")
        self.checks.append("old and latest recovery work after complete source-folder loss")

        # Find by exact independent bytes, so this test need not know the blob hash
        # algorithm or storage fan-out. Only fixture-generated vault files are read.
        blobs = [path for path in self.vault.rglob("*")
                 if path.is_file() and path.stat().st_size == len(payload)
                 and path.read_bytes() == payload]
        require(len(blobs) == 1,
                f"Expected one discoverable raw baseline binary object, found {len(blobs)}")
        blobs[0].write_bytes(b"CORRUPT OBJECT FROM ACCEPTANCE FIXTURE\n")
        before_parent = tree(self.parent)
        self.command("recover", "--vault", self.vault, "--at", first,
                     "--into", self.parent, success=False)
        for name, data in before_parent.items():
            path = self.parent / name
            require(path.exists() and (None if path.is_dir() else path.read_bytes()) == data,
                    f"Corrupt recovery overwrote preexisting output: {name}")
        unhealthy, _ = self.command("verify", "--vault", self.vault, success=False)
        require(isinstance(unhealthy, dict) and isinstance(unhealthy.get("issues"), list)
                and len(unhealthy["issues"]) > 0,
                f"Corrupt verify did not emit its JSON report: {unhealthy!r}")
        self.checks.append("corrupt blob makes recovery and integrity verification fail")

    def watch(self) -> None:
        previous = {row["id"] for row in self.history()}
        args = [str(self.exe), "watch", "--vault", str(self.vault), "--for-seconds", "8"]
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   text=True, encoding="utf-8", cwd=self.work)
        try:
            time.sleep(1.25)
            require(process.poll() is None, "Watch exited before fixture mutation")
            watched = self.root / "automatically-recorded.txt"
            watched.write_bytes(b"watch edit one\n")
            time.sleep(1.25)
            watched.write_bytes(b"watch edit two, settled bytes\x00\xff\n")
            expected = tree(self.root)
            protected = fingerprint(self.root)
            stdout, stderr = process.communicate(timeout=14)
            require(fingerprint(self.root) == protected, "Watcher mutated source")
        except BaseException:
            process.kill()
            process.communicate()
            raise
        self.commands.append({"args": args[1:], "returncode": process.returncode,
                              "stdout": stdout, "stderr": stderr})
        require(process.returncode == 0, f"Watch failed: {stderr}\n{stdout}")
        emitted = json_values(stdout)
        require(any(isinstance(row, dict) and isinstance(row.get("id"), str)
                    and row["id"] not in previous for row in emitted),
                f"Watch did not stream a new checkpoint: {stdout!r}")
        history = self.history()
        require(history[0]["id"] not in previous,
                "Automatic watch did not add a checkpoint before any manual checkpoint")
        self.recover(history[0]["id"], expected)
        self.checks.append("automatic watcher records settled edits and streams checkpoint JSON")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path, help="Existing Beforeline executable")
    options = parser.parse_args()
    exe = options.exe.resolve()
    require(exe.is_file(), f"Executable does not exist: {exe}")
    work = Path(tempfile.mkdtemp(prefix="acceptance-run-", dir=Path(__file__).resolve().parent))
    suite = Acceptance(exe, work)
    report: dict[str, Any] = {"fixture_dir": str(work), "executable": str(exe)}
    try:
        suite.run()
        report["status"] = "passed"
    except BaseException as error:
        report.update(status="failed", error=str(error), traceback=traceback.format_exc())
    report.update(checks=suite.checks, commands=suite.commands)
    report_path = work / "report.json"
    report_path.write_text(json.dumps(report, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(json.dumps({"status": report["status"], "checks": suite.checks,
                      "report": str(report_path), **({"error": report["error"]}
                       if "error" in report else {})}, indent=2, ensure_ascii=True))
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
