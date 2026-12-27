#!/usr/bin/python3
"""Private fixture: exact app frontend and common closure only, unchanged cache, reject bad input."""
import hashlib
import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile

spec = importlib.util.spec_from_file_location('selector', Path(__file__).resolve().parent.parent/'scripts/stage_ui.py')
selector = importlib.util.module_from_spec(spec)
spec.loader.exec_module(selector)
commit = '1'*40

def archive(path, entries):
    with tarfile.open(path, 'w:gz') as tar:
        for name, data in entries.items():
            item = tarfile.TarInfo(f'ui-{commit}/{name}')
            item.size = len(data)
            tar.addfile(item, io.BytesIO(data))

def fail(call):
    try:
        call()
    except ValueError:
        return
    raise AssertionError('invalid input admitted')

with tempfile.TemporaryDirectory(prefix='myterm-ui-selection-') as tmp:
    root = Path(tmp)
    entries = {name: str(name).encode() for name in selector.NAMES}
    bundle = root/'bundle.tar.gz'
    lock = root/'ui.lock'
    selection = root/'headers.sha256'
    cache = root/'cache'
    def write_lock():
        lock.write_text(f'_ui_commit={commit}\n_ui_sha256={hashlib.sha256(bundle.read_bytes()).hexdigest()}\n')
    archive(bundle, entries | {Path('unrelated/app.cpp'): b'unrelated'})
    write_lock()
    valid = ''.join(f'{hashlib.sha256(entries[name]).hexdigest()}  {name}\n' for name in sorted(entries))
    selection.write_text(valid)
    def run():
        return selector.stage(lock, bundle, cache, selection)
    staged = run()
    assert {p.relative_to(staged) for p in staged.rglob('*') if p.is_file()} == selector.NAMES
    def stat():
        return [(name, (staged/name).stat().st_ino, (staged/name).stat().st_mtime_ns) for name in sorted(entries)]
    before = stat()
    assert run() == staged and stat() == before
    selection.write_text(valid.splitlines()[0]+'\n')
    fail(run)
    selection.write_text(valid)
    original = bundle.read_bytes()
    bundle.write_bytes(original+b'wrong-digest')
    fail(run)
    archive(bundle, entries | {sorted(entries)[0]: b'wrong-content'})
    write_lock()
    fail(run)
    assert stat() == before
print('PASS exact shared frontend source selection, stable cache and corrupt input rejection')
