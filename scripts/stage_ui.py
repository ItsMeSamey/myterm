#!/usr/bin/python3
"""Select the exact authoritative MyTerm frontend and common UI closure."""
import argparse
import hashlib
import importlib.util
import os
from pathlib import Path
import re
import tempfile
import tarfile

ROOT = Path(__file__).resolve().parent.parent
CORE = ROOT / 'scripts/stage_ui_core.py'
CORE_SHA = '86b95355aca3259a41a9949840f0df9a19d12f91b57f20c7ab43e54b5a1028d6'
COMMON = frozenset(Path('qt/include/smallthingz') / name for name in (
    'desktop_ui.hpp', 'desktop_theme.hpp', 'icon_theme.hpp', 'scroll_style.hpp',
    'sharp_style.hpp', 'surface_color.hpp', 'surface_palette.hpp', 'system_palette.hpp',
    'thin_scroll_style.hpp', 'tooltip.hpp', 'widgets.hpp', 'LICENSE-myted')) | {Path('qt/licenses/MyVid-MIT.txt')}
APP = frozenset(Path('native/applications/myterm') / name for name in (
    'LICENSE', 'myterm.pri', 'myterm.svg', 'main.cpp', 'clipboard_pane_lease.hpp',
    'codex_attachment_store.hpp', 'file_drop.hpp', 'frame_retirement.hpp', 'keys.hpp',
    'notification_router.hpp', 'overview_preview.hpp', 'overview_scroll_style.hpp',
    'page_stack.hpp', 'wayland_trim.cpp', 'wayland_trim.hpp', 'wayland_trim.pro'))
NAMES = COMMON | APP

def load_core():
    if CORE.is_symlink() or hashlib.sha256(CORE.read_bytes()).hexdigest() != CORE_SHA:
        raise ValueError('shared UI staging bootstrap changed')
    spec = importlib.util.spec_from_file_location('pinned_shared_ui_stager', CORE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

def stage(lock, archive, cache, selection):
    core = load_core()
    core.require(lock.is_file() and not lock.is_symlink(), 'expected regular UI lock')
    with lock.open('rb') as stream:
        match = re.fullmatch(rb'_ui_commit=([a-f0-9]{40})\n_ui_sha256=([a-f0-9]{64})\n', core.bounded(stream, 128))
    core.require(match, 'expected two exact _ui_commit and _ui_sha256 lines in ui.lock')
    commit, digest = (field.decode() for field in match.groups())
    archive = archive or lock.with_name(f'smallthingz-ui-{commit}.tar.gz')
    with archive.open('rb') as stream:
        data = core.bounded(stream, 32 * core.MIB)
    core.require(hashlib.sha256(data).hexdigest() == digest, 'UI SHA-256 mismatch')
    core.require(selection.is_file() and not selection.is_symlink(), 'expected regular UI source selection')
    with selection.open('rb') as stream:
        selection_bytes = core.bounded(stream, 8192)
    selected = {}
    for row in selection_bytes.decode('ascii').splitlines():
        digest_line, name = row.split('  ', 1)
        path = Path(name)
        core.require(path in NAMES and name == str(path) and path not in selected and re.fullmatch(r'[a-f0-9]{64}', digest_line), 'invalid UI source selection')
        selected[path] = digest_line
    core.require(set(selected) == NAMES, 'incomplete UI source selection')
    # Reuse exactly the shared archive parser/path and expansion bounds, but
    # materialize only this app frontend and its common closure, not unrelated apps.
    all_files = core.snapshot(data, commit)
    core.require(NAMES <= all_files.keys(), 'missing selected UI source')
    files = {name: all_files[name] for name in sorted(NAMES)}
    core.require(all(hashlib.sha256(content).hexdigest() == selected[name] for name, content in files.items()), 'selected UI source hash mismatch')
    del all_files, data
    identity = hashlib.sha256(b'myterm-ui-sources-v2\0' + digest.encode() + b'\0' + selection_bytes).hexdigest()
    cache = cache.absolute()
    for directory in [*reversed(cache.parents), cache]:
        core.require(directory.name != '..' and not directory.is_symlink(), 'unsafe UI cache path')
    cache.mkdir(parents=True, exist_ok=True)
    root = cache / identity
    core.require(not root.is_symlink(), 'unsafe UI destination')
    if not root.exists():
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            tree = Path(tmp) / 'source'
            for name, content in files.items():
                target = tree / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(content)
            try:
                tree.rename(root)
            except OSError:
                if not root.is_dir():
                    raise
    core.verify(root, files)
    return root

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--lock', type=Path, default=ROOT/'ui.lock')
    parser.add_argument('--archive', type=Path, default=os.getenv('SMALLTHINGZ_UI_ARCHIVE'))
    parser.add_argument('--cache', type=Path, default=ROOT/'.tmp/ui-cache')
    parser.add_argument('--selection', type=Path, default=ROOT/'ui.headers.sha256')
    args = parser.parse_args()
    try:
        print(stage(args.lock, args.archive, args.cache, args.selection))
    except (OSError, ValueError, EOFError, tarfile.TarError) as exc:
        parser.error(str(exc))
