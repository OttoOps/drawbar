from __future__ import annotations

import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path, PurePosixPath


def outputs(log: Path, repo: str) -> dict[str, str]:
    paths: dict[str, str] = {}
    finished = False
    with log.open() as messages:
        for raw in messages:
            message = json.loads(raw)
            if message.get("reason") == "build-finished":
                finished = message.get("success") is True
            if message.get("reason") != "compiler-artifact":
                continue
            for name in message["filenames"]:
                root, match, relative = name.rpartition(f"/{repo}/target/")
                if not match or not message["manifest_path"].startswith(f"{root}/{repo}/"):
                    continue
                parts = relative.split("/")
                if any(not re.fullmatch(r"[a-zA-Z0-9_+-][a-zA-Z0-9_.+-]*", p) for p in parts):
                    raise ValueError("invalid Cargo artifact path")
                if len(parts) in (3, 4) and parts[-2] == "examples":
                    parts.pop(-2)
                if len(parts) not in (2, 3) or any(p in ("deps", "build", "incremental") for p in parts[:-1]):
                    continue
                if name == message.get("executable") or name.endswith((".rlib", ".so", ".a", ".dylib", ".dll", ".lib", ".wasm")):
                    paths[name] = relative
    if not finished:
        raise ValueError("missing successful Cargo build-finished message")
    return paths


def emit_messages(log: Path, paths: dict[str, str], target: Path) -> None:
    local = {name: str(target / relative) for name, relative in paths.items()}
    with log.open() as messages:
        for raw in messages:
            message = json.loads(raw)
            if message.get("reason") == "compiler-artifact":
                message["filenames"] = [local.get(name, name) for name in message["filenames"]]
                if message.get("executable") in local:
                    message["executable"] = local[message["executable"]]
                print(json.dumps(message, separators=(",", ":")))
            else:
                sys.stdout.write(raw)


def destination(target: Path, relative: str) -> Path:
    parent = target
    for part in PurePosixPath(relative).parts[:-1]:
        parent = parent / part
        if parent.is_symlink():
            raise ValueError(f"refusing linked output directory {parent}")
        parent.mkdir(exist_ok=True)
    path = target / relative
    if path.is_symlink() or (path.exists() and not path.is_file()):
        raise ValueError(f"refusing non-file destination {path}")
    return path


def fetch(sandbox: str, repo: str, target: Path, names: set[str]) -> None:
    if not names:
        return
    if any(p.is_symlink() for p in (target, *target.parents)):
        raise ValueError(f"refusing linked target directory {target}")
    target.mkdir(parents=True, exist_ok=True)
    files = {name: destination(target, name) for name in names}
    command = f"cd ~/{shlex.quote(repo)}/target && tar cf - --no-recursion --null -T -"
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        staging = Path(tmp)
        with tempfile.TemporaryFile(dir=staging) as archive:
            subprocess.run(
                ["timeout", "-k", "10", "600", "boat", "ssh", sandbox, "--", command],
                input=b"".join(os.fsencode(n) + b"\0" for n in sorted(names)),
                stdout=archive, check=True,
            )
            archive.seek(0)
            remaining = names.copy()
            with tarfile.open(fileobj=archive, mode="r:") as tar:
                for member in tar:
                    if member.name not in remaining or not member.isfile():
                        raise ValueError("unexpected entry in Cargo outputs")
                    remaining.remove(member.name)
                    source = tar.extractfile(member)
                    if source is None:
                        raise ValueError("missing artifact contents")
                    staged = staging / member.name
                    staged.parent.mkdir(parents=True, exist_ok=True)
                    with source, staged.open("xb") as out:
                        shutil.copyfileobj(source, out, 1024 * 1024)
                    staged.chmod(0o755 if member.mode & 0o111 else 0o644)
            if remaining:
                raise ValueError("incomplete Cargo outputs")
        for name, path in files.items():
            (staging / name).replace(destination(target, name))
            print(f"cargo-lane: copied {path}", file=sys.stderr)


if __name__ == "__main__":
    try:
        box, repository, directory, log_path = sys.argv[1:]
        log, target = Path(log_path), Path(directory).absolute()
        paths = outputs(log, repository)
        fetch(box, repository, target, set(paths.values()))
        if not os.environ.get("DRAWBAR_HIDE_JSON"):
            emit_messages(log, paths, target)
    except (OSError, ValueError, TypeError, KeyError, AttributeError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"cargo-lane: build succeeded on Boat, could not return outputs ({error})", file=sys.stderr)
        sys.exit(75)
