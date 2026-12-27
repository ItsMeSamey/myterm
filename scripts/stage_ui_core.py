"""Stage a pinned SmallThingz/ui codeload archive offline. Python 3.9+, Linux."""
import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import tarfile
import tempfile

MIB = 1024 * 1024


def require(ok, message):
    if not ok:
        raise ValueError(message)


def bounded(stream, limit):
    data = stream.read(limit + 1)
    require(len(data) <= limit, "UI input exceeds size limit")
    return data


def snapshot(data, commit):
    # Bound expanded metadata too, including PAX and GNU long names.
    with gzip.GzipFile(fileobj=io.BytesIO(data)) as gz:
        raw = bounded(gz, 64 * MIB)
    files = {}
    seen = set()
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tar:
        for item in tar:
            parts = item.name.split("/")
            require(len(seen) < 4096 and len(item.name) <= 512 and len(parts) <= 32
                    and parts[0] == "ui-" + commit and item.name not in seen
                    and all(re.fullmatch(r"[a-zA-Z0-9_.@+ -]{1,160}", p)
                            and p not in (".", "..", ".git") for p in parts),
                    "invalid or duplicate UI path or revision")
            seen.add(item.name)
            if item.isdir():
                require(item.size == 0, "invalid directory")
                continue
            require(len(parts) > 1 and item.type in (tarfile.REGTYPE, tarfile.AREGTYPE)
                    and item.sparse is None and 0 <= item.size <= 16 * MIB,
                    "expected regular UI file")
            files[Path(*parts[1:])] = tar.extractfile(item).read()
    require(files, "empty UI source")
    require(not any(d in files for p in files for d in p.parents), "conflicting paths")
    return files


def verify(root, files):
    dirs = {d for path in files for d in path.parents}
    pending = [Path(".")]
    found = 0
    while pending:
        directory = pending.pop()
        for entry in (root / directory).iterdir():
            key = directory / entry.name
            info = entry.lstat()
            if key in dirs and stat.S_ISDIR(info.st_mode):
                pending.append(key)
                continue
            require(key in files and stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                    and info.st_size == len(files[key]) and entry.read_bytes() == files[key],
                    f"unexpected or changed UI input {entry}")
            found += 1
    require(found == len(files), "incomplete UI cache")


def stage(lock, archive, cache):
    with lock.open("rb") as stream:
        match = re.fullmatch(rb"_ui_commit=([a-f0-9]{40})\n_ui_sha256=([a-f0-9]{64})\n?",
                             bounded(stream, 128))
    require(match, "expected _ui_commit and _ui_sha256 in ui.lock")
    commit, digest = (field.decode() for field in match.groups())
    archive = archive or lock.with_name(f"smallthingz-ui-{commit}.tar.gz")
    with archive.open("rb") as stream:
        data = bounded(stream, 32 * MIB)
    require(hashlib.sha256(data).hexdigest() == digest, "UI SHA-256 mismatch")
    files = snapshot(data, commit)

    # Private build directory, no concurrent untrusted writers.
    cache = cache.absolute()
    for directory in [*reversed(cache.parents), cache]:
        require(directory.name != ".." and not directory.is_symlink(), "unsafe cache path")
    cache.mkdir(parents=True, exist_ok=True)
    root = cache / digest
    require(not root.is_symlink(), "unsafe UI destination")
    if not root.exists():
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            tree = Path(tmp) / "source"
            for name, content in files.items():
                target = tree / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(content)
            try:
                tree.rename(root)
            except OSError:
                if not root.is_dir():
                    raise
    verify(root, files)
    return root


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, default=Path("ui.lock"))
    parser.add_argument("--archive", type=Path, default=os.getenv("SMALLTHINGZ_UI_ARCHIVE"))
    parser.add_argument("--cache", type=Path, default=Path("build/smallthingz"))
    args = parser.parse_args()
    try:
        print(stage(args.lock, args.archive, args.cache))
    except (OSError, ValueError, EOFError, tarfile.TarError) as exc:
        parser.error(str(exc))
